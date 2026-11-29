// whelk -- a Wayland shell written in Rust, GTK4 and GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The small JSON value the control bus and the surface contracts speak.
//!
//! WheLK has no JSON dependency: the control messages are a handful of fields,
//! and the configuration snapshots it writes for Sill, Flit and Bibelot are the
//! same values it already holds in Rust.  This module is the parser, the writer
//! and the accessors for that one value type, and nothing else.
//!
//! The encoding is deliberately lossless for the shapes WheLK sends: objects
//! keep their key order, numbers round-trip through `f64`, and a Scheme symbol
//! arrives as a JSON string because every reader of a module option accepts a
//! string for a symbol.

use std::fmt;

/// One JSON value.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    /// Array values, in document order.
    Array(Vec<Json>),
    /// Object entries, in key order.  Duplicate keys are preserved; lookups
    /// return the first, like every other reader WheLK uses.
    Object(Vec<(String, Json)>),
}

/// A parse failure and where it was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonError {
    pub message: String,
    pub offset: usize,
}

impl fmt::Display for JsonError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} at offset {}", self.message, self.offset)
    }
}

impl std::error::Error for JsonError {}

impl Json {
    /// Parse one complete JSON document.
    pub fn parse(text: &str) -> Result<Self, JsonError> {
        let mut parser = Parser {
            input: text,
            bytes: text.as_bytes(),
            index: 0,
            error: None,
        };
        let Some(root) = parser.parse_value() else {
            return Err(parser
                .error
                .take()
                .unwrap_or_else(|| parser.make_error("unexpected character")));
        };

        parser.skip_whitespace();

        if parser.index != parser.bytes.len() {
            return Err(parser.make_error("trailing content"));
        }

        Ok(root)
    }

    /// The compact one-line encoding, which is what the bus writes and what a
    /// frame in `bar.json` reads as.
    pub fn render(&self) -> String {
        let mut out = String::new();

        self.write(&mut out);

        out
    }

    /// The value with the frame's newline, ready to be written to a socket.
    pub fn line(&self) -> String {
        let mut rendered = self.render();

        rendered.push('\n');

        rendered
    }

    fn write(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(true) => out.push_str("true"),
            Self::Bool(false) => out.push_str("false"),
            Self::Number(number) => write_number(out, *number),
            Self::String(text) => write_string(out, text),
            Self::Array(values) => {
                out.push('[');

                for (index, value) in values.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }

                    value.write(out);
                }

                out.push(']');
            }
            Self::Object(entries) => {
                out.push('{');

                for (index, (key, value)) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }

                    write_string(out, key);
                    out.push(':');
                    value.write(out);
                }

                out.push('}');
            }
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        self.as_f64()
            .filter(|value| value.is_finite() && value.fract() == 0.0)
            .map(|value| value as i64)
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    pub fn array(&self) -> Option<&[Json]> {
        match self {
            Self::Array(values) => Some(values),
            _ => None,
        }
    }

    pub fn object(&self) -> Option<&[(String, Json)]> {
        match self {
            Self::Object(entries) => Some(entries),
            _ => None,
        }
    }

    pub fn len(&self) -> usize {
        self.array().map_or(0, <[Json]>::len)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn at(&self, index: usize) -> Option<&Json> {
        self.array()?.get(index)
    }

    /// The value at `key` of an object, or `None` for a missing key or a value
    /// that is not an object.
    pub fn get(&self, key: &str) -> Option<&Json> {
        self.object()?
            .iter()
            .find(|(candidate, _)| candidate == key)
            .map(|(_, value)| value)
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key)?.as_str()
    }

    pub fn get_bool(&self, key: &str, fallback: bool) -> bool {
        self.get(key).and_then(Json::as_bool).unwrap_or(fallback)
    }

    pub fn get_number(&self, key: &str, fallback: f64) -> f64 {
        self.get(key).and_then(Json::as_f64).unwrap_or(fallback)
    }

    /// A JSON object from `(key, value)` pairs, in the order given.
    pub fn object_of(entries: Vec<(&str, Json)>) -> Self {
        Self::Object(
            entries
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value))
                .collect(),
        )
    }

    /// `Some(value)` becomes the value; `None` becomes `null`.  Every optional
    /// field in a WheLK contract is written through this, so a reader never has
    /// to distinguish a missing key from an explicit null.
    pub fn optional(value: Option<Json>) -> Self {
        value.unwrap_or(Self::Null)
    }
}

impl From<&str> for Json {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<String> for Json {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<bool> for Json {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<i64> for Json {
    fn from(value: i64) -> Self {
        Self::Number(value as f64)
    }
}

impl From<u64> for Json {
    fn from(value: u64) -> Self {
        Self::Number(value as f64)
    }
}

impl From<i32> for Json {
    fn from(value: i32) -> Self {
        Self::Number(f64::from(value))
    }
}

impl From<u32> for Json {
    fn from(value: u32) -> Self {
        Self::Number(f64::from(value))
    }
}

impl From<usize> for Json {
    fn from(value: usize) -> Self {
        Self::Number(value as f64)
    }
}

impl From<f64> for Json {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl<T: Into<Json>> From<Option<T>> for Json {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Null, Into::into)
    }
}

/// A finite number is written as an integer when it has no fraction, so a
/// reader never sees `34.0` for a bar height.  A non-finite number cannot be
/// represented in JSON and is written as `null` rather than as `NaN`.
fn write_number(out: &mut String, number: f64) {
    if !number.is_finite() {
        out.push_str("null");
    } else if number.fract() == 0.0 && number.abs() < 9_007_199_254_740_992.0 {
        out.push_str(&format!("{}", number as i64));
    } else {
        out.push_str(&format!("{number}"));
    }
}

fn write_string(out: &mut String, text: &str) {
    out.push('"');

    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            character if (character as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => out.push(character),
        }
    }

    out.push('"');
}

struct Parser<'a> {
    input: &'a str,
    bytes: &'a [u8],
    index: usize,
    error: Option<JsonError>,
}

impl Parser<'_> {
    fn make_error(&self, message: &str) -> JsonError {
        JsonError {
            message: message.to_owned(),
            offset: self.index,
        }
    }

    fn fail<T>(&mut self, message: &str) -> Option<T> {
        if self.error.is_none() {
            self.error = Some(self.make_error(message));
        }

        None
    }

    fn byte(&self) -> Option<u8> {
        self.bytes.get(self.index).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.byte(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.index += 1;
        }
    }

    fn parse_value(&mut self) -> Option<Json> {
        self.skip_whitespace();

        match self.byte()? {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(Json::String),
            b't' if self.starts_with("true") => {
                self.index += 4;
                Some(Json::Bool(true))
            }
            b'f' if self.starts_with("false") => {
                self.index += 5;
                Some(Json::Bool(false))
            }
            b'n' if self.starts_with("null") => {
                self.index += 4;
                Some(Json::Null)
            }
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => self.fail("unexpected character"),
        }
    }

    fn starts_with(&self, text: &str) -> bool {
        self.input[self.index..].starts_with(text)
    }

    fn parse_object(&mut self) -> Option<Json> {
        self.index += 1;
        self.skip_whitespace();

        let mut entries = Vec::new();

        if self.byte() == Some(b'}') {
            self.index += 1;

            return Some(Json::Object(entries));
        }

        loop {
            self.skip_whitespace();

            let key = self.parse_string()?;

            self.skip_whitespace();

            if self.byte() != Some(b':') {
                return self.fail("expected ':'");
            }

            self.index += 1;

            let value = self.parse_value()?;

            entries.push((key, value));

            self.skip_whitespace();

            match self.byte() {
                Some(b',') => self.index += 1,
                Some(b'}') => {
                    self.index += 1;

                    return Some(Json::Object(entries));
                }
                _ => return self.fail("expected ',' or '}'"),
            }
        }
    }

    fn parse_array(&mut self) -> Option<Json> {
        self.index += 1;
        self.skip_whitespace();

        let mut values = Vec::new();

        if self.byte() == Some(b']') {
            self.index += 1;

            return Some(Json::Array(values));
        }

        loop {
            values.push(self.parse_value()?);

            self.skip_whitespace();

            match self.byte() {
                Some(b',') => self.index += 1,
                Some(b']') => {
                    self.index += 1;

                    return Some(Json::Array(values));
                }
                _ => return self.fail("expected ',' or ']'"),
            }
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        if self.byte() != Some(b'"') {
            return self.fail("expected a string");
        }

        self.index += 1;

        let mut text = String::new();

        loop {
            let Some(byte) = self.byte() else {
                return self.fail("unterminated string");
            };

            match byte {
                b'"' => {
                    self.index += 1;

                    return Some(text);
                }
                b'\\' => {
                    self.index += 1;

                    let Some(escape) = self.byte() else {
                        return self.fail("unterminated escape");
                    };

                    self.index += 1;

                    match escape {
                        b'"' => text.push('"'),
                        b'\\' => text.push('\\'),
                        b'/' => text.push('/'),
                        b'b' => text.push('\u{8}'),
                        b'f' => text.push('\u{c}'),
                        b'n' => text.push('\n'),
                        b'r' => text.push('\r'),
                        b't' => text.push('\t'),
                        b'u' => text.push(self.parse_unicode_escape()?),
                        _ => return self.fail("unknown escape"),
                    }
                }
                byte if byte < 0x20 => return self.fail("control character in string"),
                _ => {
                    // Copy the whole UTF-8 sequence: `input` is a `str`, so a
                    // slice bounded by a character boundary is valid.
                    let character = self.input[self.index..].chars().next()?;

                    text.push(character);
                    self.index += character.len_utf8();
                }
            }
        }
    }

    /// Decode `\uXXXX`, combining a surrogate pair into one character.
    ///
    /// A lone surrogate has no character, so it becomes U+FFFD: a peer that
    /// mis-encodes one code point should not cost the frame that carries it,
    /// and the replacement character is what every lenient JSON reader does.
    /// A malformed escape (a non-hex digit) is still an error.
    fn parse_unicode_escape(&mut self) -> Option<char> {
        let first = self.parse_hex4()?;

        if (0xD800..0xDC00).contains(&first) {
            if !self.starts_with("\\u") {
                return Some('\u{FFFD}');
            }

            self.index += 2;

            let second = self.parse_hex4()?;

            if !(0xDC00..0xE000).contains(&second) {
                return Some('\u{FFFD}');
            }

            let combined = 0x1_0000 + ((first - 0xD800) << 10) + (second - 0xDC00);

            return Some(char::from_u32(combined).unwrap_or('\u{FFFD}'));
        }

        if (0xDC00..0xE000).contains(&first) {
            return Some('\u{FFFD}');
        }

        Some(char::from_u32(first).unwrap_or('\u{FFFD}'))
    }

    fn parse_hex4(&mut self) -> Option<u32> {
        let mut value = 0u32;

        for _ in 0..4 {
            let digit = self.byte()?;

            self.index += 1;

            let digit = match digit {
                b'0'..=b'9' => u32::from(digit - b'0'),
                b'a'..=b'f' => u32::from(digit - b'a') + 10,
                b'A'..=b'F' => u32::from(digit - b'A') + 10,
                _ => return None,
            };

            value = value * 16 + digit;
        }

        Some(value)
    }

    fn parse_number(&mut self) -> Option<Json> {
        let start = self.index;

        if self.byte() == Some(b'-') {
            self.index += 1;
        }

        let digits_start = self.index;

        while matches!(self.byte(), Some(b'0'..=b'9')) {
            self.index += 1;
        }

        if self.index == digits_start {
            return self.fail("expected a number");
        }

        if self.byte() == Some(b'.') {
            self.index += 1;

            let fraction_start = self.index;

            while matches!(self.byte(), Some(b'0'..=b'9')) {
                self.index += 1;
            }

            if self.index == fraction_start {
                return self.fail("expected a digit after '.'");
            }
        }

        if matches!(self.byte(), Some(b'e' | b'E')) {
            self.index += 1;

            if matches!(self.byte(), Some(b'+' | b'-')) {
                self.index += 1;
            }

            let exponent_start = self.index;

            while matches!(self.byte(), Some(b'0'..=b'9')) {
                self.index += 1;
            }

            if self.index == exponent_start {
                return self.fail("expected an exponent");
            }
        }

        self.input[start..self.index]
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .map(Json::Number)
            .or_else(|| self.fail("number out of range"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_renders_the_shapes_the_bus_uses() {
        let text =
            r#"{"id":7,"method":"clipboard.copy","params":{"text":"a \"quote\"\n","count":3}}"#;
        let value = Json::parse(text).expect("valid JSON");

        assert_eq!(
            value.get("method").and_then(Json::as_str),
            Some("clipboard.copy")
        );
        assert_eq!(
            value
                .get("params")
                .and_then(|params| params.get_str("text")),
            Some("a \"quote\"\n")
        );
        assert_eq!(value.render(), text);
    }

    #[test]
    fn renders_integers_without_a_fraction() {
        assert_eq!(Json::from(34).render(), "34");
        assert_eq!(Json::from(0.5).render(), "0.5");
        assert_eq!(Json::from(f64::NAN).render(), "null");
    }

    #[test]
    fn escapes_control_characters_and_round_trips_them() {
        let value = Json::String("tab\there\u{1}".to_owned());
        let rendered = value.render();

        assert_eq!(rendered, r#""tab\there\u0001""#);
        assert_eq!(Json::parse(&rendered), Ok(value));
    }

    #[test]
    fn decodes_surrogate_pairs_and_replaces_a_lone_one() {
        let value = Json::parse(r#""\ud83d\ude00""#).expect("valid pair");

        assert_eq!(value, Json::String("😀".to_owned()));
        // A lone surrogate becomes the replacement character rather than
        // costing the frame that carries it.
        assert_eq!(
            Json::parse(r#""\ud83d""#),
            Ok(Json::String("\u{FFFD}".to_owned()))
        );
        assert!(Json::parse(r#""\uZZZZ""#).is_err());
    }

    #[test]
    fn rejects_trailing_content_and_unterminated_values() {
        assert!(Json::parse("{} {}").is_err());
        assert!(Json::parse(r#"{"a":"#).is_err());
        assert!(Json::parse("").is_err());
    }

    #[test]
    fn object_helpers_keep_order_and_answer_missing_keys() {
        let value = Json::object_of(vec![("b", Json::Bool(true)), ("a", Json::Null)]);

        assert_eq!(value.render(), r#"{"b":true,"a":null}"#);
        assert!(value.get("a").is_some_and(Json::is_null));
        assert!(value.get("missing").is_none());
        assert!(value.get_bool("b", false));
        assert_eq!(value.get_number("b", 9.5), 9.5);
    }
}
