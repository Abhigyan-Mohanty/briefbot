//! Text helpers that behave like Python's str methods, `re` whitespace and html.unescape.
#![allow(dead_code)]
use std::collections::HashMap;
use std::sync::OnceLock;

pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// `str.splitlines()`
pub fn splitlines(s: &str) -> Vec<&str> {
    let (mut out, mut from) = (vec![], 0);
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if matches!(c, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}') {
            out.push(&s[from..i]);
            from = i + c.len_utf8();
            if c == '\r' && it.peek().is_some_and(|(_, n)| *n == '\n') {
                it.next();
                from += 1;
            }
        }
    }
    if from < s.len() {
        out.push(&s[from..]);
    }
    out
}

/// `re.sub(r"\s+", " ", s).strip()`
pub fn squeeze(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for w in s.split(is_space).filter(|w| !w.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    out
}

/// `s[:n]`, counting characters.
pub fn head(s: &str, n: usize) -> &str {
    s.char_indices().nth(n).map_or(s, |(i, _)| &s[..i])
}

/// `s[-n:]`, counting characters.
pub fn tail(s: &str, n: usize) -> &str {
    if n == 0 {
        return "";
    }
    s.char_indices().rev().nth(n - 1).map_or(s, |(i, _)| &s[i..])
}

fn entities() -> &'static HashMap<&'static str, String> {
    static T: OnceLock<HashMap<&'static str, String>> = OnceLock::new();
    T.get_or_init(|| {
        include_str!("html5.tsv")
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .map(|(k, v)| (k, v.split(' ').filter_map(|h| char::from_u32(u32::from_str_radix(h, 16).ok()?)).collect()))
            .collect()
    })
}

fn charref(num: u32) -> String {
    const C1: [u32; 32] = [
        0x20ac, 0x81, 0x201a, 0x192, 0x201e, 0x2026, 0x2020, 0x2021, 0x2c6, 0x2030, 0x160, 0x2039, 0x152, 0x8d, 0x17d, 0x8f, 0x90, 0x2018, 0x2019,
        0x201c, 0x201d, 0x2022, 0x2013, 0x2014, 0x2dc, 0x2122, 0x161, 0x203a, 0x153, 0x9d, 0x17e, 0x178,
    ];
    match num {
        0 | 0xD800..=0xDFFF | 0x110000.. => "\u{fffd}".into(),
        0x0d => "\r".into(),
        0x80..=0x9f => char::from_u32(C1[num as usize - 0x80]).unwrap().into(),
        1..=8 | 0xe..=0x1f | 0x7f | 0xfdd0..=0xfdef | 0xb => String::new(),
        n if n & 0xfffe == 0xfffe => String::new(),
        n => char::from_u32(n).map(String::from).unwrap_or_default(),
    }
}

/// `html.unescape(s)`
pub fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let body = &rest[1..];
        let (text, used) = if let Some(num) = body.strip_prefix('#') {
            let (digits, radix, pre) = match num.strip_prefix(['x', 'X']) {
                Some(h) => (h, 16, 2),
                None => (num, 10, 1),
            };
            let n = digits.bytes().take_while(|b| (*b as char).is_digit(radix)).count();
            if n == 0 {
                ("&".to_string(), 0)
            } else {
                let v = u32::from_str_radix(digits[..n].trim_start_matches('0'), radix).unwrap_or(if digits[..n].bytes().all(|b| b == b'0') { 0 } else { u32::MAX });
                (charref(v), pre + n + digits[n..].starts_with(';') as usize)
            }
        } else {
            let name_len: usize = body.chars().take(32).take_while(|c| !"\t\n\x0c <&#;".contains(*c)).map(|c| c.len_utf8()).sum();
            let semi = body[name_len..].starts_with(';');
            let full = &body[..name_len + semi as usize];
            if name_len == 0 {
                ("&".to_string(), 0)
            } else if let Some(v) = entities().get(full) {
                (v.clone(), full.len())
            } else {
                // the longest known name without a semicolon, as browsers do ("&notit" is "¬it")
                match (2..full.len()).rev().filter(|&n| full.is_char_boundary(n)).find_map(|n| entities().get(&full[..n]).map(|v| (v, n))) {
                    Some((v, n)) => (format!("{v}{}", &full[n..]), full.len()),
                    None => (format!("&{full}"), full.len()),
                }
            }
        };
        out.push_str(&text);
        rest = &rest[1 + used..];
    }
    out.push_str(rest);
    out
}

/// HTML to text: script/style/head blocks dropped, `breaks` and block ends to newlines, tags to spaces.
pub fn html_text(s: &str, breaks: &regex::Regex) -> String {
    static TAG: OnceLock<regex::Regex> = OnceLock::new();
    let tag = TAG.get_or_init(|| regex::Regex::new("<[^>]+>").unwrap());
    let t = drop_blocks(s);
    let t = breaks.replace_all(&t, "\n");
    unescape(&tag.replace_all(&t, " "))
}

/// `re.sub(r"(?is)<(script|style|head)\b.*?</\1>", " ", s)`
fn drop_blocks(s: &str) -> String {
    let low = s.to_ascii_lowercase();
    let (mut out, mut from, mut at) = (String::new(), 0, 0);
    while let Some(i) = low[at..].find('<').map(|i| i + at) {
        at = i + 1;
        for name in ["script", "style", "head"] {
            let Some(after) = low[at..].strip_prefix(name) else { continue };
            if after.chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let body = at + name.len();
            let end = format!("</{name}>");
            if let Some(j) = low[body..].find(&end) {
                out.push_str(&s[from..i]);
                out.push(' ');
                from = body + j + end.len();
                at = from;
            }
            break;
        }
    }
    out.push_str(&s[from..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unescape_like_python() {
        for (a, b) in [("&amp;lt; &notit; &#8217;&#x27;&#128;&#0;&#1;x & &; &bogus; &copy2024 &AMP", "&lt; ¬it; ’'€\u{fffd}x & &; &bogus; ©2024 &"), ("&#99999999999;", "\u{fffd}")] {
            assert_eq!(unescape(a), b);
        }
    }

    #[test]
    fn lines_and_slices() {
        assert_eq!(splitlines("a\r\nb\n\nc\u{2028}d"), ["a", "b", "", "c", "d"]);
        assert_eq!((head("héllo", 2), tail("héllo", 4), tail("ab", 5)), ("hé", "éllo", "ab"));
        assert_eq!(squeeze(" a\u{a0}\n b "), "a b");
    }

    #[test]
    fn blocks() {
        let br = regex::Regex::new(r"(?i)<br\s*/?>|</(p|div|tr|li)>").unwrap();
        assert_eq!(squeeze(&html_text("<HEAD><title>x</title></HEAD><header>h</header><p>a &amp; b</p><script>1<2</script>c", &br)), "h a & b c");
    }
}
