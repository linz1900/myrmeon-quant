//! Canonical JSON (sorted object keys, no floats) used for every identity digest
//! and for the bounded typed IPC/control wire.

use crate::error::{EconError, Result};
use crate::sha256::{sha256, Digest32};
use std::collections::BTreeMap;

pub const MAX_DEPTH: usize = 64;
pub const MAX_DOCUMENT_BYTES: usize = 16 * 1024 * 1024;
/// Separate disk-state ceiling. Never use this to parse a network/control frame.
pub const MAX_PERSISTED_WORKER_STATE_BYTES: usize = 256 * 1024 * 1024;
/// Separate bounded economic image parser; does not change IPC limits.
pub const MAX_PERSISTED_ECONOMIC_STATE_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Array(Vec<Json>),
    Object(BTreeMap<String, Json>),
}

impl Json {
    pub fn str(value: impl Into<String>) -> Json {
        Json::Str(value.into())
    }

    pub fn int(value: i64) -> Json {
        Json::Int(value)
    }

    pub fn array(values: Vec<Json>) -> Json {
        Json::Array(values)
    }

    pub fn object() -> Json {
        Json::Object(BTreeMap::new())
    }

    pub fn set(mut self, key: impl Into<String>, value: Json) -> Json {
        if let Json::Object(ref mut map) = self {
            map.insert(key.into(), value);
        }
        self
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(map) => map.get(key),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Int(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&Vec<Json>> {
        match self {
            Json::Array(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&BTreeMap<String, Json>> {
        match self {
            Json::Object(v) => Some(v),
            _ => None,
        }
    }

    pub fn str_field(&self, key: &str) -> Result<&str> {
        self.get(key)
            .and_then(Json::as_str)
            .ok_or_else(|| EconError::InvalidJson(format!("missing string field {key}")))
    }

    pub fn int_field(&self, key: &str) -> Result<i64> {
        self.get(key)
            .and_then(Json::as_i64)
            .ok_or_else(|| EconError::InvalidJson(format!("missing integer field {key}")))
    }

    pub fn bool_field(&self, key: &str) -> Result<bool> {
        self.get(key)
            .and_then(Json::as_bool)
            .ok_or_else(|| EconError::InvalidJson(format!("missing boolean field {key}")))
    }

    /// Configuration defaults apply only to absent fields. Reject a malformed enclosing
    /// object and explicit nulls, as well as values of the wrong type.
    fn optional_field<'a, T>(&'a self, key: &str, kind: &str, read: impl FnOnce(&'a Json) -> Option<T>) -> Result<Option<T>> {
        let fields = self.as_object().ok_or_else(|| EconError::InvalidJson(format!("expected object containing {key}")))?;
        fields.get(key).map(|item| read(item).ok_or_else(|| EconError::InvalidJson(format!("{key} must be {kind}")))).transpose()
    }

    pub fn config_int(&self, key: &str) -> Result<Option<i64>> {
        self.optional_field(key, "an integer", Json::as_i64)
    }

    pub fn config_integer_in(&self, key: &str, min: i64, max: i64) -> Result<Option<i64>> {
        let result = self.config_int(key)?;
        if result.is_some_and(|n| !(min..=max).contains(&n)) {
            return Err(EconError::InvalidInput(format!("{key} outside supported range {min}..={max}")));
        }
        Ok(result)
    }

    pub fn uint_field<T: TryFrom<i64>>(&self, key: &str) -> Result<T> {
        T::try_from(self.int_field(key)?).map_err(|_| EconError::InvalidJson(format!("{key} is outside the supported unsigned integer range")))
    }

    pub fn config_fields(&self, section: &str, supported: &[&str]) -> Result<()> {
        let fields=self.as_object().ok_or_else(||EconError::InvalidJson(format!("{section} must be an object")))?;
        if let Some(key)=fields.keys().find(|key|!supported.contains(&key.as_str())) {
            return Err(EconError::InvalidJson(format!("unsupported setting {section}.{key}")));
        }
        Ok(())
    }

    pub fn config_str(&self, key: &str) -> Result<Option<&str>> {
        self.optional_field(key, "a string", Json::as_str)
    }

    pub fn config_bool(&self, key: &str) -> Result<Option<bool>> {
        self.optional_field(key, "a boolean", Json::as_bool)
    }

    pub fn config_array(&self, key: &str) -> Result<Option<&Vec<Json>>> {
        self.optional_field(key, "an array", Json::as_array)
    }

    pub fn config_object(&self, key: &str) -> Result<Option<&Json>> {
        self.optional_field(key, "an object", |v| v.as_object().map(|_| v))
    }

    /// Canonical UTF-8 bytes: object keys sorted by UTF-8 byte order, no whitespace,
    /// integers only, minimal JSON string escaping.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(256);
        write_value(self, &mut out);
        out
    }

    pub fn canonical_string(&self) -> String {
        // Canonical JSON is always valid UTF-8: the writer only emits UTF-8.
        String::from_utf8(self.canonical_bytes()).expect("canonical JSON is UTF-8")
    }

    pub fn parse(text: &str) -> Result<Json> {
        Self::parse_with_limit(text, MAX_DOCUMENT_BYTES)
    }

    /// Only for a verified, bounded local Worker state. Syntax/depth checks are unchanged.
    pub fn parse_persisted_worker_state(text: &str) -> Result<Json> {
        Self::parse_with_limit(text, MAX_PERSISTED_WORKER_STATE_BYTES)
    }

    pub fn parse_persisted_economic_state(text: &str) -> Result<Json> {
        Self::parse_with_limit(text, MAX_PERSISTED_ECONOMIC_STATE_BYTES)
    }

    fn parse_with_limit(text: &str, limit: usize) -> Result<Json> {
        if text.len() > limit {
            return Err(EconError::InvalidJson("document too large".into()));
        }
        // Tolerate a UTF-8 BOM: configuration files are often written by Windows tools.
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut parser = Parser {
            bytes: text.as_bytes(),
            pos: 0,
        };
        let value = parser.parse_value(0)?;
        parser.skip_ws();
        if parser.pos != parser.bytes.len() {
            return Err(EconError::InvalidJson(format!(
                "trailing bytes at offset {}",
                parser.pos
            )));
        }
        Ok(value)
    }
}

fn write_value(value: &Json, out: &mut Vec<u8>) {
    match value {
        Json::Null => out.extend_from_slice(b"null"),
        Json::Bool(true) => out.extend_from_slice(b"true"),
        Json::Bool(false) => out.extend_from_slice(b"false"),
        Json::Int(v) => out.extend_from_slice(v.to_string().as_bytes()),
        Json::Str(s) => write_string(s, out),
        Json::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_value(item, out);
            }
            out.push(b']');
        }
        Json::Object(map) => {
            out.push(b'{');
            for (i, (key, item)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_string(key, out);
                out.push(b':');
                write_value(item, out);
            }
            out.push(b'}');
        }
    }
}

fn write_string(s: &str, out: &mut Vec<u8>) {
    out.push(b'"');
    for ch in s.chars() {
        match ch {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            '\u{08}' => out.extend_from_slice(b"\\b"),
            '\u{0c}' => out.extend_from_slice(b"\\f"),
            c if (c as u32) < 0x20 => {
                out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes());
            }
            c => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn expect(&mut self, byte: u8) -> Result<()> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(EconError::InvalidJson(format!(
                "expected byte {} at offset {}",
                byte as char, self.pos
            )))
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<Json> {
        if depth > MAX_DEPTH {
            return Err(EconError::InvalidJson("nesting too deep".into()));
        }
        self.skip_ws();
        match self.peek() {
            Some(b'n') => {
                self.literal(b"null")?;
                Ok(Json::Null)
            }
            Some(b't') => {
                self.literal(b"true")?;
                Ok(Json::Bool(true))
            }
            Some(b'f') => {
                self.literal(b"false")?;
                Ok(Json::Bool(false))
            }
            Some(b'"') => Ok(Json::Str(self.parse_string()?)),
            Some(b'[') => self.parse_array(depth),
            Some(b'{') => self.parse_object(depth),
            Some(b'-') | Some(b'0'..=b'9') => self.parse_number(),
            Some(other) => Err(EconError::InvalidJson(format!(
                "unexpected byte {} at offset {}",
                other as char, self.pos
            ))),
            None => Err(EconError::InvalidJson("unexpected end of input".into())),
        }
    }

    fn literal(&mut self, text: &[u8]) -> Result<()> {
        if self.bytes[self.pos..].starts_with(text) {
            self.pos += text.len();
            Ok(())
        } else {
            Err(EconError::InvalidJson(format!(
                "invalid literal at offset {}",
                self.pos
            )))
        }
    }

    fn parse_number(&mut self) -> Result<Json> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while let Some(b'0'..=b'9') = self.peek() {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return Err(EconError::InvalidJson(format!(
                "invalid number at offset {start}"
            )));
        }
        if matches!(self.peek(), Some(b'.') | Some(b'e') | Some(b'E')) {
            return Err(EconError::InvalidJson(
                "non-integer numbers are forbidden in financial JSON".into(),
            ));
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| EconError::InvalidJson("number is not UTF-8".into()))?;
        let value = text
            .parse::<i64>()
            .map_err(|_| EconError::InvalidJson(format!("integer out of range: {text}")))?;
        Ok(Json::Int(value))
    }

    fn parse_string(&mut self) -> Result<String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let byte = self
                .peek()
                .ok_or_else(|| EconError::InvalidJson("unterminated string".into()))?;
            match byte {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let escape = self
                        .peek()
                        .ok_or_else(|| EconError::InvalidJson("unterminated escape".into()))?;
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{08}'),
                        b'f' => out.push('\u{0c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let first = self.parse_hex4()?;
                            let ch = if (0xd800..0xdc00).contains(&first) {
                                self.expect(b'\\')?;
                                self.expect(b'u')?;
                                let second = self.parse_hex4()?;
                                if !(0xdc00..0xe000).contains(&second) {
                                    return Err(EconError::InvalidJson(
                                        "invalid surrogate pair".into(),
                                    ));
                                }
                                let combined =
                                    0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00);
                                char::from_u32(combined).ok_or_else(|| {
                                    EconError::InvalidJson("invalid code point".into())
                                })?
                            } else {
                                char::from_u32(first).ok_or_else(|| {
                                    EconError::InvalidJson("invalid code point".into())
                                })?
                            };
                            out.push(ch);
                        }
                        other => {
                            return Err(EconError::InvalidJson(format!(
                                "invalid escape \\{}",
                                other as char
                            )))
                        }
                    }
                }
                b if b < 0x20 => {
                    return Err(EconError::InvalidJson(
                        "raw control character in string".into(),
                    ))
                }
                _ => {
                    // Copy one complete unescaped UTF-8 run. Validating the entire
                    // remaining document for each character made large frames quadratic.
                    let start = self.pos;
                    while self.pos < self.bytes.len() {
                        let b = self.bytes[self.pos];
                        if b < 0x20 || b == b'"' || b == b'\\' { break; }
                        self.pos += 1;
                    }
                    let run = std::str::from_utf8(&self.bytes[start..self.pos])
                        .map_err(|_| EconError::InvalidJson("string is not valid UTF-8".into()))?;
                    out.push_str(run);
                }
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u32> {
        if self.pos + 4 > self.bytes.len() {
            return Err(EconError::InvalidJson("truncated \\u escape".into()));
        }
        let mut value = 0u32;
        for i in 0..4 {
            let byte = self.bytes[self.pos + i];
            let digit = match byte {
                b'0'..=b'9' => (byte - b'0') as u32,
                b'a'..=b'f' => (byte - b'a' + 10) as u32,
                b'A'..=b'F' => (byte - b'A' + 10) as u32,
                _ => return Err(EconError::InvalidJson("invalid \\u escape".into())),
            };
            value = value * 16 + digit;
        }
        self.pos += 4;
        Ok(value)
    }

    fn parse_array(&mut self, depth: usize) -> Result<Json> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.parse_value(depth + 1)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Array(items));
                }
                _ => {
                    return Err(EconError::InvalidJson(format!(
                        "expected , or ] at offset {}",
                        self.pos
                    )))
                }
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<Json> {
        self.expect(b'{')?;
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Object(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect(b':')?;
            let value = self.parse_value(depth + 1)?;
            if map.insert(key.clone(), value).is_some() {
                return Err(EconError::InvalidJson(format!("duplicate key {key}")));
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Object(map));
                }
                _ => {
                    return Err(EconError::InvalidJson(format!(
                        "expected , or }} at offset {}",
                        self.pos
                    )))
                }
            }
        }
    }
}

/// SHA-256 over canonical JSON bytes.
pub fn digest_json(value: &Json) -> Digest32 {
    sha256(&value.canonical_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Json {
        Json::object()
            .set("zeta", Json::int(1))
            .set("alpha", Json::str("a\"b\\c\n"))
            .set(
                "nested",
                Json::array(vec![Json::Null, Json::Bool(true), Json::int(-5)]),
            )
    }

    #[test]
    fn canonical_keys_are_sorted_and_stable() {
        let json = sample();
        assert_eq!(
            json.canonical_string(),
            "{\"alpha\":\"a\\\"b\\\\c\\n\",\"nested\":[null,true,-5],\"zeta\":1}"
        );
        let reparsed = Json::parse(&json.canonical_string()).unwrap();
        assert_eq!(reparsed.canonical_string(), json.canonical_string());
        assert_eq!(digest_json(&json), digest_json(&reparsed));
    }

    #[test]
    fn rejects_floats_and_duplicates() {
        assert!(Json::parse("{\"a\":1.5}").is_err());
        assert!(Json::parse("{\"a\":1,\"a\":2}").is_err());
        assert!(Json::parse("{\"a\":1,}").is_err());
        assert!(Json::parse("[1,2").is_err());
        assert!(Json::parse("1e5").is_err());
    }

    #[test]
    fn unicode_escapes_roundtrip() {
        let json = Json::parse("{\"s\":\"\\u4e2d\\u6587 \\ud83d\\ude00\"}").unwrap();
        assert_eq!(json.str_field("s").unwrap(), "\u{4e2d}\u{6587} \u{1f600}");
        assert_eq!(Json::parse(&json.canonical_string()).unwrap(), json);
    }

    #[test]
    fn nesting_limit_enforced() {
        let deep = "[".repeat(200) + &"]".repeat(200);
        assert!(Json::parse(&deep).is_err());
    }

    #[test]
    fn integer_bounds_enforced() {
        assert!(Json::parse("9223372036854775808").is_err());
        assert_eq!(Json::parse("-9223372036854775808").unwrap(), Json::int(i64::MIN));
    }
}
