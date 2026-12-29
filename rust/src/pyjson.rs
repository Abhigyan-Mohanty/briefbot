//! JSON text and value conversions that match Python's `json.dumps`, `str()` and `bool()`, so files, hashes
//! and HTTP replies stay byte-for-byte compatible with the Python version of this program.
#![allow(dead_code)]
use serde_json::{Number, Value};
use std::fmt::Write;

/// Python's `repr(float)`.
pub fn float_repr(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    let a = x.abs();
    if a != 0.0 && !(1e-4..1e16).contains(&a) {
        let s = format!("{x:e}"); // 1e-5, 1.5e16
        let (m, e) = s.split_once('e').unwrap();
        let n: i32 = e.parse().unwrap();
        return format!("{m}e{}{:02}", if n < 0 { '-' } else { '+' }, n.abs());
    }
    format!("{x:?}")
}

pub fn number(n: &Number) -> String {
    match (n.as_i64(), n.as_u64()) {
        (Some(i), _) => i.to_string(),
        (_, Some(u)) => u.to_string(),
        _ => float_repr(n.as_f64().unwrap_or(0.0)),
    }
}

pub fn quote(out: &mut String, s: &str, ascii: bool) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => write!(out, "\\u{:04x}", c as u32).unwrap(),
            c if ascii && (c as u32) > 0x7e => {
                let mut b = [0u16; 2];
                for u in c.encode_utf16(&mut b) {
                    write!(out, "\\u{u:04x}").unwrap();
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn newline(out: &mut String, indent: Option<usize>, depth: usize) {
    if let Some(n) = indent {
        out.push('\n');
        out.extend(std::iter::repeat_n(' ', n * depth));
    }
}

fn put(out: &mut String, v: &Value, ascii: bool, sort: bool, indent: Option<usize>, depth: usize) {
    let sep = if indent.is_some() { "," } else { ", " };
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&number(n)),
        Value::String(s) => quote(out, s, ascii),
        Value::Array(a) if a.is_empty() => out.push_str("[]"),
        Value::Object(o) if o.is_empty() => out.push_str("{}"),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(sep);
                }
                newline(out, indent, depth + 1);
                put(out, x, ascii, sort, indent, depth + 1);
            }
            newline(out, indent, depth);
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            let mut items: Vec<_> = o.iter().collect();
            if sort {
                items.sort_by(|a, b| a.0.cmp(b.0));
            }
            for (i, (k, x)) in items.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(sep);
                }
                newline(out, indent, depth + 1);
                quote(out, k, ascii);
                out.push_str(": ");
                put(out, x, ascii, sort, indent, depth + 1);
            }
            newline(out, indent, depth);
            out.push('}');
        }
    }
}

/// `json.dumps(v)`
pub fn dumps(v: &Value) -> String {
    let mut s = String::new();
    put(&mut s, v, true, false, None, 0);
    s
}

/// `json.dumps(v, ensure_ascii=False)`
pub fn dumps_utf8(v: &Value) -> String {
    let mut s = String::new();
    put(&mut s, v, false, false, None, 0);
    s
}

/// `json.dumps(v, sort_keys=True)`
pub fn dumps_sorted(v: &Value) -> String {
    let mut s = String::new();
    put(&mut s, v, true, true, None, 0);
    s
}

/// `json.dumps(v, indent=n, ensure_ascii=False)`
pub fn dumps_indent(v: &Value, n: usize) -> String {
    let mut s = String::new();
    put(&mut s, v, false, false, Some(n), 0);
    s
}

/// `json.loads(s)`. Python accepts lone surrogate escapes (`\ud83d`); they become U+FFFD here.
pub fn loads(s: &str) -> Result<Value, serde_json::Error> {
    serde_json::from_str(s).or_else(|e| if s.contains("\\u") { serde_json::from_str(&fix_surrogates(s)).map_err(|_| e) } else { Err(e) })
}

fn fix_surrogates(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |i: usize| -> Option<u32> {
        (b.get(i) == Some(&b'\\') && b.get(i + 1) == Some(&b'u')).then(|| s.get(i + 2..i + 6)).flatten().and_then(|h| u32::from_str_radix(h, 16).ok())
    };
    let (mut out, mut i, mut from) = (String::with_capacity(s.len()), 0, 0);
    while i < b.len() {
        if b[i] != b'\\' {
            i += 1;
            continue;
        }
        match hex(i) {
            Some(0xD800..=0xDBFF) if matches!(hex(i + 6), Some(0xDC00..=0xDFFF)) => i += 12,
            Some(0xD800..=0xDFFF) => {
                out.push_str(&s[from..i]);
                out.push_str("\\ufffd");
                i += 6;
                from = i;
            }
            Some(_) => i += 6,
            None => i += 2,
        }
    }
    out.push_str(&s[from..]);
    out
}

/// Python's `str(v)` for a decoded JSON value.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => s.clone(),
        Value::Number(n) => number(n),
        _ => py_repr(v),
    }
}

/// Python's `repr(v)`.
pub fn py_repr(v: &Value) -> String {
    match v {
        Value::String(s) => str_repr(s),
        Value::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!("{{{}}}", o.iter().map(|(k, x)| format!("{}: {}", str_repr(k), py_repr(x))).collect::<Vec<_>>().join(", ")),
        _ => py_str(v),
    }
}

/// Python's `repr(str)`.
pub fn str_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::from(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => write!(out, "\\x{:02x}", c as u32).unwrap(),
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

/// Python's `repr(bytes)`.
pub fn bytes_repr(b: &[u8]) -> String {
    let q = if b.contains(&b'\'') && !b.contains(&b'"') { b'"' } else { b'\'' };
    let mut out = format!("b{}", q as char);
    for &c in b {
        match c {
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            c if c == q => {
                out.push('\\');
                out.push(c as char);
            }
            0x20..=0x7e => out.push(c as char),
            c => write!(out, "\\x{c:02x}").unwrap(),
        }
    }
    out.push(q as char);
    out
}

/// Python's truth value of a decoded JSON value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dumps_like_python() {
        assert_eq!(dumps(&json!({"a": [1, 2.0, 0.1, null, true], "é": "😀\n\u{7f}"})), r#"{"a": [1, 2.0, 0.1, null, true], "\u00e9": "\ud83d\ude00\n\u007f"}"#);
        assert_eq!(dumps_utf8(&json!("é–")), "\"é–\"");
        assert_eq!(dumps_sorted(&json!({"b": 1, "a": {"d": 1, "c": 2}})), r#"{"a": {"c": 2, "d": 1}, "b": 1}"#);
        assert_eq!(dumps_indent(&json!({"a": [], "b": [1]}), 2), "{\n  \"a\": [],\n  \"b\": [\n    1\n  ]\n}");
    }

    #[test]
    fn floats() {
        for (x, s) in [(1e-5, "1e-05"), (1.5e16, "1.5e+16"), (1e22, "1e+22"), (0.0001, "0.0001"), (5.0, "5.0"), (123456789.125, "123456789.125")] {
            assert_eq!(float_repr(x), s);
        }
    }

    #[test]
    fn lone_surrogates_are_read() {
        assert_eq!(loads(r#"["\ud83d\ude00 \ud83d x \\ud83d"]"#).unwrap(), json!(["😀 \u{fffd} x \\ud83d"]));
    }

    #[test]
    fn reprs() {
        assert_eq!(str_repr("it's"), "\"it's\"");
        assert_eq!(bytes_repr(b"a'b\xff"), "b\"a'b\\xff\"");
        assert_eq!(py_str(&json!([1, "a", null])), "[1, 'a', None]");
    }
}
