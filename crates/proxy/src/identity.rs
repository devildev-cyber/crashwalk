//! What makes two steps "the same step": their content, and how often that content has occurred.
//!
//! Position is not part of it, so requests that run in parallel may change places. Values are not part
//! of it either, so a key that is random on every attempt does not matter.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Identifies a step across runs: a hash of its content, and its occurrence counted from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct StepId {
    pub content: u32,
    pub occurrence: u32,
}

impl fmt::Display for StepId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:08x}.{}", self.content, self.occurrence)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("'{0}' is not a step id; expected eight hexadecimal digits, a dot and a count, such as 5f2c91aa.1")]
pub struct BadStepId(String);

impl FromStr for StepId {
    type Err = BadStepId;

    fn from_str(text: &str) -> Result<Self, BadStepId> {
        let bad = || BadStepId(text.to_owned());
        let (content, occurrence) = text.split_once('.').ok_or_else(bad)?;
        if content.len() != 8 || !content.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad());
        }
        if !occurrence.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        let content = u32::from_str_radix(content, 16).map_err(|_| bad())?;
        match occurrence.parse() {
            Ok(occurrence) if occurrence > 0 => Ok(StepId { content, occurrence }),
            Ok(_) | Err(_) => Err(bad()),
        }
    }
}

impl TryFrom<String> for StepId {
    type Error = BadStepId;

    fn try_from(text: String) -> Result<Self, BadStepId> {
        text.parse()
    }
}

impl From<StepId> for String {
    fn from(id: StepId) -> String {
        id.to_string()
    }
}

/// FNV-1a. It must give the same result in every version, because replay commands contain it.
#[must_use]
pub fn hash(content: &str) -> u32 {
    content.bytes().fold(0x811c_9dc5, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193))
}

/// Reduce a SQL text to what stays the same between attempts: literals become `?`, comments and
/// layout disappear. Returns an empty string for a text that contains no statement.
#[must_use]
pub fn sql_content(sql: &str) -> String {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(sql.len());
    let mut at = 0;
    let mut gap = false;
    while at < chars.len() {
        let c = chars[at];
        let next = chars.get(at + 1).copied();
        if c.is_whitespace() {
            gap = true;
            at += 1;
            continue;
        }
        if c == '-' && next == Some('-') {
            while at < chars.len() && chars[at] != '\n' {
                at += 1;
            }
            gap = true;
            continue;
        }
        if c == '/' && next == Some('*') {
            at = skip_block_comment(&chars, at);
            gap = true;
            continue;
        }
        if gap && !out.is_empty() {
            out.push(' ');
        }
        gap = false;
        let in_word = out.chars().next_back().is_some_and(is_word);
        if c == '\'' {
            at = skip_quoted(&chars, at, '\'', false);
            out.push('?');
        } else if !in_word && is_string_prefix(c) && next == Some('\'') {
            at = skip_quoted(&chars, at + 1, '\'', matches!(c, 'e' | 'E'));
            out.push('?');
        } else if c == '"' {
            let end = skip_quoted(&chars, at, '"', false);
            out.extend(&chars[at..end]);
            at = end;
        } else if c == '$' && !in_word && dollar_tag(&chars, at).is_some() {
            at = skip_dollar_quoted(&chars, at);
            out.push('?');
        } else if c == '$' {
            // A parameter such as $1 is part of the content.
            out.push(c);
            at += 1;
            while at < chars.len() && chars[at].is_ascii_digit() {
                out.push(chars[at]);
                at += 1;
            }
        } else if !in_word && (c.is_ascii_digit() || (c == '.' && next.is_some_and(|n| n.is_ascii_digit()))) {
            at = skip_number(&chars, at);
            out.push('?');
        } else {
            out.push(c);
            at += 1;
        }
    }
    let trimmed = out.trim_matches(|c: char| c == ';' || c.is_whitespace());
    trimmed.to_owned()
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_string_prefix(c: char) -> bool {
    matches!(c, 'e' | 'E' | 'b' | 'B' | 'x' | 'X' | 'n' | 'N')
}

/// `at` is the opening quote. Returns the position after the closing one, or the end of the text.
fn skip_quoted(chars: &[char], mut at: usize, quote: char, backslash: bool) -> usize {
    at += 1;
    while at < chars.len() {
        if backslash && chars[at] == '\\' {
            at += 2;
        } else if chars[at] == quote {
            if chars.get(at + 1) == Some(&quote) {
                at += 2;
            } else {
                return at + 1;
            }
        } else {
            at += 1;
        }
    }
    chars.len()
}

/// PostgreSQL block comments can be nested.
fn skip_block_comment(chars: &[char], mut at: usize) -> usize {
    let mut depth = 0;
    while at < chars.len() {
        match (chars[at], chars.get(at + 1)) {
            ('/', Some('*')) => {
                depth += 1;
                at += 2;
            }
            ('*', Some('/')) => {
                depth -= 1;
                at += 2;
                if depth == 0 {
                    return at;
                }
            }
            _ => at += 1,
        }
    }
    chars.len()
}

/// The length of `$tag$` when `at` starts one. `$1` is a parameter, not a tag.
fn dollar_tag(chars: &[char], at: usize) -> Option<usize> {
    let mut end = at + 1;
    while let Some(&c) = chars.get(end) {
        if c == '$' {
            return Some(end + 1 - at);
        }
        if !is_word(c) || (end == at + 1 && c.is_ascii_digit()) {
            return None;
        }
        end += 1;
    }
    None
}

fn skip_dollar_quoted(chars: &[char], at: usize) -> usize {
    let Some(length) = dollar_tag(chars, at) else {
        return at + 1;
    };
    let tag = &chars[at..at + length];
    let mut end = at + length;
    while end + length <= chars.len() {
        if &chars[end..end + length] == tag {
            return end + length;
        }
        end += 1;
    }
    chars.len()
}

fn skip_number(chars: &[char], mut at: usize) -> usize {
    while let Some(&c) = chars.get(at) {
        let exponent_sign = matches!(c, '+' | '-') && matches!(chars[at - 1], 'e' | 'E') && at > 0;
        if is_word(c) || c == '.' || exponent_sign {
            at += 1;
        } else {
            break;
        }
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_and_layout_do_not_matter() {
        let cases = [
            ("SELECT 1", "SELECT ?"),
            ("SELECT  1.5e-3 ;\n", "SELECT ?"),
            ("select 'it''s', E'a\\'b', b'01'", "select ?, ?, ?"),
            ("UPDATE t2 SET a_1 = 'x' WHERE id = $1", "UPDATE t2 SET a_1 = ? WHERE id = $1"),
            ("SELECT $$a 'b' $1$$, $x$ $$ $x$", "SELECT ?, ?"),
            ("SELECT \"a 1\"\"b\" FROM t", "SELECT \"a 1\"\"b\" FROM t"),
            ("/* a /* b */ c */ SELECT 1 -- 5\n + 2", "SELECT ? + ?"),
            ("INSERT INTO k VALUES ('5f2c-91aa')", "INSERT INTO k VALUES (?)"),
            ("", ""),
            (" ; ", ""),
            ("-- ping", ""),
            ("/* open", ""),
            ("SELECT 'open", "SELECT ?"),
            ("SELECT 'é', \"ü\"", "SELECT ?, \"ü\""),
        ];
        for (sql, expected) in cases {
            assert_eq!(sql_content(sql), expected, "for {sql:?}");
        }
    }

    #[test]
    fn different_statements_stay_different() {
        assert_ne!(sql_content("SELECT a FROM t"), sql_content("SELECT b FROM t"));
        assert_ne!(sql_content("SELECT $1"), sql_content("SELECT $2"));
    }

    #[test]
    fn ids_survive_a_round_trip() {
        let id = StepId { content: hash("POST /charges"), occurrence: 12 };
        assert_eq!(id.to_string().parse(), Ok(id));
        for bad in ["", "5f2c91aa", "5f2c91aa.0", "5f2c91aa.", "5f2c91a.1", "+f2c91aa.1", "5f2c91aa.+1", "5f2c91aa.1.1"]
        {
            assert!(bad.parse::<StepId>().is_err(), "{bad} was accepted");
        }
    }

    #[test]
    fn the_hash_never_changes() {
        assert_eq!(hash(""), 0x811c_9dc5);
        assert_eq!(hash("a"), 0xe40c_292c);
        assert_eq!(hash("foobar"), 0xbf9c_f968);
    }
}
