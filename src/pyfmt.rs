//! Python-compatible value formatting.
//!
//! Saved snapshots, inline schema fingerprints and rendered Markdown cells are
//! compared across runs, including runs made by the earlier Python tool, so
//! `json.dumps`, `str()` and `repr()` are reproduced byte for byte.

use std::fmt::Write as _;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Number, Value};

/// How to serialize: the subset of `json.dumps` arguments the tool uses.
#[derive(Clone, Copy, Default)]
pub struct JsonStyle {
    pub indent: Option<usize>,
    pub sort_keys: bool,
    pub ensure_ascii: bool,
}

/// `json.dumps(value, ...)`.
pub fn dumps(value: &Value, style: JsonStyle) -> String {
    let mut out = String::new();
    write_json(&mut out, value, style, 0);
    out
}

/// Canonical form used for order-insensitive equality and fingerprints.
pub fn canon(value: &Value) -> String {
    dumps(
        value,
        JsonStyle {
            sort_keys: true,
            ..JsonStyle::default()
        },
    )
}

fn newline(out: &mut String, indent: usize, level: usize) {
    out.push('\n');
    out.extend(std::iter::repeat_n(' ', indent * level));
}

fn write_json(out: &mut String, value: &Value, style: JsonStyle, level: usize) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => match number(n) {
            s if s == "inf" => out.push_str("Infinity"),
            s if s == "-inf" => out.push_str("-Infinity"),
            s => out.push_str(&s),
        },
        Value::String(s) => write_json_string(out, s, style.ensure_ascii),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                separator(out, style, level + 1, i);
                write_json(out, item, style, level + 1);
            }
            if let Some(indent) = style.indent {
                newline(out, indent, level);
            }
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            if style.sort_keys {
                entries.sort_by(|a, b| a.0.cmp(b.0));
            }
            out.push('{');
            for (i, (key, item)) in entries.into_iter().enumerate() {
                separator(out, style, level + 1, i);
                write_json_string(out, key, style.ensure_ascii);
                out.push_str(": ");
                write_json(out, item, style, level + 1);
            }
            if let Some(indent) = style.indent {
                newline(out, indent, level);
            }
            out.push('}');
        }
    }
}

fn separator(out: &mut String, style: JsonStyle, level: usize, index: usize) {
    if index > 0 {
        out.push(',');
        if style.indent.is_none() {
            out.push(' ');
        }
    }
    if let Some(indent) = style.indent {
        newline(out, indent, level);
    }
}

fn write_json_string(out: &mut String, s: &str, ensure_ascii: bool) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (ensure_ascii && (c as u32) > 0x7e) => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `repr()` of a parsed JSON number: integers keep every digit, floats follow
/// Python's shortest round-trip form.
fn number(n: &Number) -> String {
    let text = n.as_str();
    if text.contains(['.', 'e', 'E']) {
        float(text.parse().unwrap_or(f64::NAN))
    } else if text == "-0" {
        "0".to_string()
    } else {
        text.to_string()
    }
}

/// `repr(float)`.
pub fn float(f: f64) -> String {
    if f.is_nan() {
        return "nan".to_string();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf" } else { "-inf" }.to_string();
    }
    let sci = format!("{f:e}");
    let (mantissa, exponent) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if f != 0.0 && !(-4..16).contains(&exponent) {
        let sign = if exponent < 0 { '-' } else { '+' };
        return format!("{mantissa}e{sign}{:02}", exponent.abs());
    }
    let mut plain = format!("{f}");
    if !plain.contains('.') {
        plain.push_str(".0");
    }
    plain
}

/// `str(value)`.
pub fn str_of(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => repr(other),
    }
}

/// `repr(value)`.
pub fn repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => number(n),
        Value::String(s) => repr_str(s),
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(repr).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Object(map) => {
            let inner: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{}: {}", repr_str(k), repr(v)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
    }
}

/// `repr()` of a list of strings.
pub fn repr_str_list(items: &[String]) -> String {
    let inner: Vec<String> = items.iter().map(|s| repr_str(s)).collect();
    format!("[{}]", inner.join(", "))
}

static NON_PRINTABLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{C}\p{Z}]$").expect("valid regex"));

/// `repr(str)`.
pub fn repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            ' ' => out.push(' '),
            c if NON_PRINTABLE.is_match(c.encode_utf8(&mut [0; 4])) => {
                let code = c as u32;
                let _ = match code {
                    0..=0xff => write!(out, "\\x{code:02x}"),
                    0x100..=0xffff => write!(out, "\\u{code:04x}"),
                    _ => write!(out, "\\U{code:08x}"),
                };
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

#[cfg(test)]
mod tests {
    //! Expected strings were checked against CPython.
    use super::*;
    use serde_json::json;

    #[test]
    fn floats_match_repr() {
        for (input, expected) in [
            (2.5, "2.5"),
            (100.0, "100.0"),
            (-0.0, "-0.0"),
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (1e-5, "1e-05"),
            (0.0001, "0.0001"),
            (1.5e300, "1.5e+300"),
        ] {
            assert_eq!(float(input), expected);
        }
    }

    #[test]
    fn numbers_keep_integer_precision() {
        let text = "[123456789012345678901234567890, -0, 1.50, 1E2]";
        let value: Value = serde_json::from_str(text).expect("valid JSON");
        assert_eq!(
            repr(&value),
            "[123456789012345678901234567890, 0, 1.5, 100.0]"
        );
    }

    #[test]
    fn dumps_matches_json_module() {
        let value = json!({"b": [1, {}], "a": "é\u{1f600}\u{7f}\n"});
        assert_eq!(canon(&value), "{\"a\": \"é😀\u{7f}\\n\", \"b\": [1, {}]}");
        let style = JsonStyle {
            indent: Some(2),
            ensure_ascii: true,
            ..JsonStyle::default()
        };
        assert_eq!(
            dumps(&value, style),
            "{\n  \"b\": [\n    1,\n    {}\n  ],\n  \"a\": \"\\u00e9\\ud83d\\ude00\\u007f\\n\"\n}"
        );
    }

    #[test]
    fn repr_matches_python() {
        let value = json!({"a": [true, null, "it's", "q\"'", "x\u{a0}\n"]});
        assert_eq!(
            repr(&value),
            r#"{'a': [True, None, "it's", 'q"\'', 'x\xa0\n']}"#
        );
    }
}
