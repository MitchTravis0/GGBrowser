//! Query syntax.
//!
//! Words are separated by spaces and must all appear in the name. Quotes keep spaces together
//! and turn off filters, so `"ext:pdf"` searches for that text. Filters:
//!
//! - `ext:pdf,docx`: files with any of these extensions
//! - `size:>10m`, `size:1k..5m`: files by size; k, m, g and t are powers of 1024
//! - `date:2024`, `date:>=2024-03`, `date:2024-01-01..2024-02-15`: modified date, in UTC
//! - `under:"C:\My Files"`: everything inside a folder, given by its full path
//!
//! Several `ext:` filters add up. All other conditions must hold together.

use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;
use std::time::{Duration, Instant};

use crate::fold::fold;
use crate::order::Order;

/// A parsed query, and how to sort what it finds. All text in it is folded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub(crate) words: Vec<Vec<u8>>,
    /// Extensions with their leading dot.
    pub(crate) exts: Vec<Vec<u8>>,
    pub(crate) size: Option<Span>,
    pub(crate) date: Option<Span>,
    /// Folder paths, split into parts.
    pub(crate) under: Vec<Vec<Vec<u8>>>,
    /// Not part of the text.
    pub order: Order,
    /// When to give up, checked now and then. Not part of the text.
    pub(crate) until: Option<Instant>,
}

/// Inclusive range, wide enough for both sizes and dates. Empty if `lo > hi`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    lo: i128,
    hi: i128,
}

impl Span {
    const ALL: Self = Self { lo: i128::MIN, hi: i128::MAX };

    pub(crate) fn contains(self, value: impl Into<i128>) -> bool {
        let value = value.into();
        self.lo <= value && value <= self.hi
    }

    fn and(self, other: Self) -> Self {
        Self { lo: self.lo.max(other.lo), hi: self.hi.min(other.hi) }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct QueryError(String);

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for QueryError {}

impl Query {
    pub fn sorted(self, order: Order) -> Self {
        Self { order, ..self }
    }

    /// Gives up after this long.
    pub fn within(self, time: Duration) -> Self {
        Self { until: Some(Instant::now() + time), ..self }
    }

    /// Words, extensions and folders to look for, which decide how much work it is.
    pub fn parts(&self) -> usize {
        self.words.len() + self.exts.len() + self.under.len()
    }
}

impl FromStr for Query {
    type Err = QueryError;

    fn from_str(text: &str) -> Result<Self, QueryError> {
        // Zero bytes separate names in the index, so a word containing one could match across two.
        if text.contains('\0') {
            return Err(QueryError("names cannot contain a zero byte".into()));
        }
        let mut query = Self::default();
        for token in tokens(text) {
            let filter = token.text.split_once(':').filter(|(key, _)| token.unquoted > key.len());
            let Some((key, value)) = filter else {
                query.words.push(fold(token.text.as_bytes()));
                continue;
            };
            let error = |hint: &str| QueryError(format!("{key}: needs {hint}"));
            match key.to_ascii_lowercase().as_str() {
                "ext" => {
                    for ext in value.split(',') {
                        let ext = ext.strip_prefix('.').unwrap_or(ext);
                        if ext.is_empty() {
                            return Err(error("extensions, such as ext:pdf,docx"));
                        }
                        query.exts.push(fold(format!(".{ext}").as_bytes()));
                    }
                }
                "size" => {
                    let span = parse_span(value, parse_size)
                        .ok_or_else(|| error("a size, such as size:>10m or size:1k..5m"))?;
                    query.size = Some(query.size.unwrap_or(Span::ALL).and(span));
                }
                "date" => {
                    let span = parse_span(value, parse_date)
                        .ok_or_else(|| error("a date, such as date:2024 or date:>2024-03-31"))?;
                    query.date = Some(query.date.unwrap_or(Span::ALL).and(span));
                }
                "under" => {
                    if value.is_empty() {
                        return Err(error("a folder path"));
                    }
                    let parts = value.split(['/', '\\']).filter(|part| !part.is_empty());
                    query.under.push(parts.map(|part| fold(part.as_bytes())).collect());
                }
                // Not a filter we know, so treat it as text.
                _ => query.words.push(fold(token.text.as_bytes())),
            }
        }
        // Saying something twice changes nothing, except for how it is written.
        let mut seen = HashSet::new();
        query.exts.retain(|ext| seen.insert(ext.clone()));
        let mut seen = HashSet::new();
        query.under.retain(|path| seen.insert(path.clone()));
        Ok(query)
    }
}

struct Token {
    text: String,
    /// Bytes of `text` that come before the first quote.
    unquoted: usize,
}

fn tokens(text: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut unquoted = None;
    let mut in_quotes = false;
    for c in text.chars().chain([' ']) {
        if c == '"' {
            in_quotes = !in_quotes;
            unquoted.get_or_insert(current.len());
        } else if c.is_whitespace() && !in_quotes {
            let unquoted = unquoted.take().unwrap_or(current.len());
            if !current.is_empty() {
                tokens.push(Token { text: std::mem::take(&mut current), unquoted });
            }
        } else {
            current.push(c);
        }
    }
    // Only reached with a missing closing quote. Drop the space added above.
    if in_quotes {
        current.pop();
        if !current.is_empty() {
            tokens.push(Token { text: current, unquoted: unquoted.unwrap_or(0) });
        }
    }
    tokens
}

/// Parses `X`, `=X`, `>X`, `>=X`, `<X`, `<=X`, `X..Y`, `X..` and `..Y`.
fn parse_span(text: &str, parse: fn(&str) -> Option<Span>) -> Option<Span> {
    if let Some((lo, hi)) = text.split_once("..") {
        if lo.is_empty() && hi.is_empty() {
            return None;
        }
        let side = |s: &str| if s.is_empty() { Some(Span::ALL) } else { parse(s) };
        return Some(Span { lo: side(lo)?.lo, hi: side(hi)?.hi });
    }
    if let Some(rest) = text.strip_prefix(">=") {
        Some(Span { lo: parse(rest)?.lo, ..Span::ALL })
    } else if let Some(rest) = text.strip_prefix("<=") {
        Some(Span { hi: parse(rest)?.hi, ..Span::ALL })
    } else if let Some(rest) = text.strip_prefix('>') {
        Some(Span { lo: parse(rest)?.hi + 1, ..Span::ALL })
    } else if let Some(rest) = text.strip_prefix('<') {
        Some(Span { hi: parse(rest)?.lo - 1, ..Span::ALL })
    } else {
        parse(text.strip_prefix('=').unwrap_or(text))
    }
}

fn parse_size(text: &str) -> Option<Span> {
    let text = text.to_ascii_lowercase();
    let text = text.strip_suffix('b').unwrap_or(&text);
    let (digits, shift) = match text.as_bytes().last()? {
        b'k' => (&text[..text.len() - 1], 10),
        b'm' => (&text[..text.len() - 1], 20),
        b'g' => (&text[..text.len() - 1], 30),
        b't' => (&text[..text.len() - 1], 40),
        _ => (text, 0),
    };
    let bytes = i128::from(number(digits)?) << shift;
    Some(Span { lo: bytes, hi: bytes })
}

fn parse_date(text: &str) -> Option<Span> {
    let mut parts = text.split('-');
    let year = parts.next().filter(|y| y.len() == 4).and_then(number)?;
    let month = parts.next().map(number);
    let day = parts.next().map(number);
    if parts.next().is_some() {
        return None;
    }
    let (first, days) = match (month, day) {
        (None, _) => (day_number(year, 1, 1), if is_leap(year) { 366 } else { 365 }),
        (Some(month), day) => {
            let month = month.filter(|m| (1..=12).contains(m))?;
            let length = month_length(year, month);
            match day {
                None => (day_number(year, month, 1), length),
                Some(day) => {
                    let day = day.filter(|d| (1..=length).contains(d))?;
                    (day_number(year, month, day), 1)
                }
            }
        }
    };
    let lo = i128::from(first) * 86_400;
    Some(Span { lo, hi: lo + i128::from(days) * 86_400 - 1 })
}

fn number(digits: &str) -> Option<u64> {
    let valid = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    valid.then(|| digits.parse().ok())?
}

fn is_leap(year: u64) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

fn month_length(year: u64, month: u64) -> u64 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 in the Gregorian calendar.
fn day_number(year: u64, month: u64, day: u64) -> i64 {
    // Count years from March so that the leap day comes last. Shift by 400 years to stay positive.
    let (y, m) = if month > 2 { (year + 400, month - 3) } else { (year + 399, month + 9) };
    let days = y * 365 + y / 4 - y / 100 + y / 400 + (m * 153 + 2) / 5 + day - 1;
    days as i64 - 719_468 - 146_097
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Query {
        text.parse().unwrap()
    }

    fn range(span: Option<Span>) -> (i128, i128) {
        let span = span.unwrap();
        (span.lo, span.hi)
    }

    #[test]
    fn words_and_quotes() {
        assert_eq!(parse("  Foo\tBAR ").words, [b"foo", b"bar"]);
        assert_eq!(parse(r#""My File" x"#).words, [&b"my file"[..], b"x"]);
        assert_eq!(parse(r#""ext:pdf""#).words, [b"ext:pdf"]);
        assert_eq!(parse(r#"e"xt:pdf""#).words, [b"ext:pdf"]);
        assert_eq!(parse(r#""open end"#).words, [b"open end"]);
        assert_eq!(parse(r#""" ""#).words, [b""; 0]);
        assert_eq!(parse("std::vec c:").words, [&b"std::vec"[..], b"c:"]);
        assert_eq!(parse(""), Query::default());
    }

    #[test]
    fn filters() {
        assert_eq!(parse("EXT:PDF,.Tar.gz ext:c").exts, [&b".pdf"[..], b".tar.gz", b".c"]);
        let under = parse(r#"under:"C:\My Files/Sub\""#).under;
        assert_eq!(under, [[&b"c:"[..], b"my files", b"sub"]]);
        assert_eq!(parse("under:/").under, [[b""; 0]]);
    }

    #[test]
    fn sizes() {
        assert_eq!(range(parse("size:10").size), (10, 10));
        assert_eq!(range(parse("size:>1KB").size), (1025, i128::MAX));
        assert_eq!(range(parse("size:<=2m").size), (i128::MIN, 2 << 20));
        assert_eq!(range(parse("size:1k..2k").size), (1024, 2048));
        assert_eq!(range(parse("size:>5 size:<9").size), (6, 8));
    }

    #[test]
    fn dates() {
        assert_eq!(range(parse("date:1970-01-01").date), (0, 86_399));
        // Checked against a published Unix time: 2024-02-29 00:00:00 UTC is 1709164800.
        assert_eq!(range(parse("date:2024-02-29").date), (1_709_164_800, 1_709_251_199));
        assert_eq!(range(parse("date:1970").date), (0, 365 * 86_400 - 1));
        assert_eq!(range(parse("date:>1970-01").date), (31 * 86_400, i128::MAX));
        assert_eq!(range(parse("date:<1970").date), (i128::MIN, -1));
    }

    #[test]
    fn bad_filters_are_errors() {
        for text in [
            "ext:",
            "ext:a,,b",
            "size:",
            "size:x",
            "size:..",
            "size:-1",
            "size:99999999999999999999",
            "date:24",
            "date:2023-02-29",
            "date:2024-13",
            "date:2024-1-1-1",
            "under:",
            "b\0c",
            "\"b\0c\"",
        ] {
            assert!(text.parse::<Query>().is_err(), "{text}");
        }
    }
}
