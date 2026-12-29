//! Reads received mail: headers (RFC 2047), MIME parts, and the text body Python's
//! `EmailMessage.get_body(("plain", "html"))` would pick.
#![allow(dead_code)]
use crate::pytext::{squeeze, strip};
use jiff::{civil, tz, Timestamp};
use regex::Regex;
use std::sync::OnceLock;

#[derive(Debug, Default)]
pub struct Part {
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub parts: Vec<Part>,
}

fn find(h: &[u8], n: &[u8], from: usize) -> Option<usize> {
    h[from.min(h.len())..].windows(n.len()).position(|w| w == n).map(|i| i + from)
}

/// Header bytes to text. Bytes that are not ASCII are read as UTF-8 where possible.
fn raw_text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn lines_of(b: &[u8]) -> impl Iterator<Item = &[u8]> {
    b.split_inclusive(|&c| c == b'\n')
}

fn chomp(l: &[u8]) -> &[u8] {
    let l = l.strip_suffix(b"\n").unwrap_or(l);
    l.strip_suffix(b"\r").unwrap_or(l)
}

pub fn parse(raw: &[u8]) -> Part {
    parse_at(raw, 0)
}

fn parse_at(raw: &[u8], depth: usize) -> Part {
    let mut p = Part::default();
    let mut used = 0;
    let mut cur: Option<(String, Vec<u8>)> = None;
    for (i, line) in lines_of(raw).enumerate() {
        let l = chomp(line);
        if l.is_empty() {
            used += line.len();
            break;
        }
        if (l[0] == b' ' || l[0] == b'\t') && cur.is_some() {
            cur.as_mut().unwrap().1.extend_from_slice(l);
        } else if let Some(c) = l.iter().position(|&b| b == b':').filter(|&c| c > 0 && l[..c].iter().all(|b| (33..=126).contains(b))) {
            if let Some((n, v)) = cur.take() {
                p.headers.push((n, raw_text(&v)));
            }
            // only blanks on the first line go, as in Python: "Message-ID:\n <x>" keeps its blank
            let from = l[c + 1..].iter().position(|b| !b" \t".contains(b)).map_or(l.len(), |n| c + 1 + n);
            cur = Some((raw_text(&l[..c]), l[from..].to_vec()));
        } else if i == 0 && l.starts_with(b"From ") {
            // mbox line
        } else {
            break; // not a header: the body starts here
        }
        used += line.len();
    }
    if let Some((n, v)) = cur.take() {
        p.headers.push((n, raw_text(&v)));
    }
    let body = &raw[used..];
    if p.main_type() == "multipart" && depth < 50 {
        if let Some(b) = p.param("content-type", "boundary") {
            if let Some(parts) = split_parts(body, b.trim_end()) {
                p.parts = parts.into_iter().map(|b| parse_at(b, depth + 1)).collect();
                return p;
            }
        }
    }
    p.body = body.to_vec();
    p
}

/// `None` when the boundary never shows up.
fn split_parts<'a>(body: &'a [u8], boundary: &str) -> Option<Vec<&'a [u8]>> {
    let mark = format!("--{boundary}").into_bytes();
    let (mut out, mut start, mut at) = (vec![], None, 0);
    for line in lines_of(body) {
        let l = chomp(line);
        let next = at + line.len();
        if let Some(rest) = l.strip_prefix(mark.as_slice()) {
            let end = rest.starts_with(b"--") && rest[2..].iter().all(|b| b" \t".contains(b));
            if end || rest.iter().all(|b| b" \t".contains(b)) {
                if let Some(s) = start {
                    out.push(chomp(&body[s..at]));
                }
                start = Some(next);
                if end {
                    return Some(out);
                }
            }
        }
        at = next;
    }
    out.push(&body[start?..]);
    Some(out)
}

impl Part {
    pub fn raw(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// A free-text header, decoded.
    pub fn text(&self, name: &str) -> Option<String> {
        self.raw(name).map(decode_words)
    }

    /// An address header, decoded and written the standard way (`"Doe, John" <a@b>`).
    pub fn addresses(&self, name: &str) -> Option<String> {
        self.raw(name).map(|v| parse_addresses(v).iter().map(|(n, a)| format_address(n, a)).collect::<Vec<_>>().join(", "))
    }

    fn content_type(&self) -> String {
        let v = self.raw("content-type").unwrap_or("text/plain");
        let t = v.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        if t.split('/').filter(|x| !x.is_empty()).count() == 2 && t.matches('/').count() == 1 { t } else { "text/plain".into() }
    }

    pub fn is_html(&self) -> bool {
        self.content_type() == "text/html"
    }

    fn main_type(&self) -> String {
        self.content_type().split('/').next().unwrap().to_string()
    }

    /// A header parameter (RFC 2231 forms included).
    pub fn param(&self, header: &str, name: &str) -> Option<String> {
        let v = self.raw(header)?;
        let mut fields = vec![String::new()];
        let (mut q, mut esc) = (false, false);
        for c in v.chars() {
            if esc {
                esc = false;
            } else if c == '\\' && q {
                esc = true;
            } else if c == '"' {
                q = !q;
            } else if c == ';' && !q {
                fields.push(String::new());
                continue;
            }
            fields.last_mut().unwrap().push(c);
        }
        let mut sections: Vec<(u32, bool, String)> = vec![];
        for f in &fields[1..] {
            let Some((k, val)) = f.split_once('=') else { continue };
            let (k, val) = (k.trim().to_ascii_lowercase(), val.trim());
            let val = match val.strip_prefix('"') {
                Some(x) => {
                    let mut s = String::new();
                    let mut it = x.chars();
                    while let Some(c) = it.next() {
                        match c {
                            '"' => break,
                            '\\' => s.extend(it.next()),
                            c => s.push(c),
                        }
                    }
                    s
                }
                None => val.to_string(),
            };
            if k == name {
                return Some(val);
            }
            if let Some(ext) = k.strip_prefix(name).and_then(|r| r.strip_prefix('*')) {
                let encoded = ext.is_empty() || ext.ends_with('*');
                sections.push((ext.trim_end_matches('*').parse().unwrap_or(0), encoded, val));
            }
        }
        if sections.is_empty() {
            return None;
        }
        sections.sort_by_key(|s| s.0);
        let (mut bytes, mut charset) = (vec![], "utf-8".to_string());
        for (i, (_, enc, v)) in sections.iter().enumerate() {
            let mut v = v.as_str();
            if i == 0 && *enc {
                if let [cs, _, rest] = v.splitn(3, '\'').collect::<Vec<_>>()[..] {
                    charset = cs.to_string();
                    v = rest;
                }
            }
            if *enc { bytes.extend(percent_decode(v)) } else { bytes.extend_from_slice(v.as_bytes()) }
        }
        Some(decode_charset(&bytes, &charset).unwrap_or_else(|| raw_text(&bytes)))
    }

    fn is_attachment(&self) -> bool {
        self.raw("content-disposition").is_some_and(|v| v.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("attachment"))
    }

    fn find_body<'a>(&'a self, root_multipart: bool, best: &mut Option<(usize, &'a Part)>) {
        if self.is_attachment() || best.is_some_and(|b| b.0 == 0) {
            return;
        }
        let t = self.content_type();
        let prio = match t.as_str() {
            "text/plain" => 0,
            "text/html" => 1,
            _ if t.starts_with("multipart/") && root_multipart => {
                if t == "multipart/related" {
                    let start = self.param("content-type", "start");
                    let first = start.and_then(|s| self.parts.iter().find(|p| p.raw("content-id") == Some(&s))).or(self.parts.first());
                    if let Some(p) = first {
                        p.find_body(root_multipart, best);
                    }
                } else {
                    for p in &self.parts {
                        p.find_body(root_multipart, best);
                    }
                }
                return;
            }
            _ => return,
        };
        if best.is_none_or(|b| prio < b.0) {
            *best = Some((prio, self));
        }
    }

    pub fn text_body(&self) -> Option<&Part> {
        let mut best = None;
        self.find_body(!self.parts.is_empty(), &mut best);
        best.map(|b| b.1)
    }

    /// Decoded text of this part; `None` if its charset is unknown.
    pub fn content(&self) -> Option<String> {
        let cte = self.raw("content-transfer-encoding").unwrap_or("").trim().to_ascii_lowercase();
        let bytes = match cte.as_str() {
            "quoted-printable" => decode_qp(&self.body, false),
            "base64" => decode_b64(&self.body),
            _ => self.body.clone(),
        };
        decode_charset(&bytes, &self.param("content-type", "charset").unwrap_or_else(|| "ascii".into()))
    }
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let (mut out, mut i) = (vec![], 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| s.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    out
}

pub fn decode_qp(b: &[u8], header: bool) -> Vec<u8> {
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    let hex = |c: Option<&u8>| c.and_then(|c| (*c as char).to_digit(16)).map(|d| d as u8);
    while i < b.len() {
        match b[i] {
            b'=' => match (b.get(i + 1), hex(b.get(i + 1)), hex(b.get(i + 2))) {
                (_, Some(h), Some(l)) => {
                    out.push(h << 4 | l);
                    i += 3;
                }
                (None, ..) => i += 1,
                (Some(b'\n'), ..) => i += 2,
                (Some(b'\r'), ..) => i = b[i..].iter().position(|&c| c == b'\n').map_or(b.len(), |n| i + n + 1),
                (Some(b'='), ..) => {
                    out.push(b'=');
                    i += 2;
                }
                _ => {
                    out.push(b'=');
                    i += 1;
                }
            },
            b'_' if header => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

pub fn decode_b64(b: &[u8]) -> Vec<u8> {
    let (mut out, mut acc, mut n) = (Vec::with_capacity(b.len() * 3 / 4), 0u32, 0);
    for &c in b {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' if n >= 2 => break,
            _ => continue,
        };
        acc = acc << 6 | v as u32;
        n += 1;
        if n == 4 {
            out.extend_from_slice(&acc.to_be_bytes()[1..]);
            (acc, n) = (0, 0);
        }
    }
    match n {
        2 => out.push((acc >> 4) as u8),
        3 => out.extend_from_slice(&((acc >> 2) as u16).to_be_bytes()),
        _ => {}
    }
    out
}

pub fn decode_charset(b: &[u8], charset: &str) -> Option<String> {
    let c = charset.trim().trim_matches('"').to_ascii_lowercase().replace('_', "-");
    Some(match c.as_str() {
        "utf-8" | "utf8" | "u8" => String::from_utf8_lossy(b).into_owned(),
        "ascii" | "us-ascii" | "646" | "ansi-x3.4-1968" => b.iter().map(|&x| if x < 128 { x as char } else { '\u{fffd}' }).collect(),
        "iso-8859-1" | "iso8859-1" | "latin-1" | "latin1" | "l1" | "8859" | "cp819" => b.iter().map(|&x| x as char).collect(),
        _ => {
            let label = c.strip_prefix("cp").filter(|n| n.starts_with("125")).map(|n| format!("windows-{n}")).unwrap_or(c);
            encoding_rs::Encoding::for_label(label.as_bytes())?.decode_with_bom_removal(b).0.into_owned()
        }
    })
}

/// Decodes RFC 2047 words; blanks between two of them disappear.
pub fn decode_words(s: &str) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    let r = R.get_or_init(|| Regex::new(r"=\?([^?\s]+)\?([QqBb])\?([^?]*)\?=").unwrap());
    if !s.contains("=?") {
        return s.to_string();
    }
    let (mut out, mut last, mut after_word) = (String::new(), 0, false);
    for c in r.captures_iter(s) {
        let m = c.get(0).unwrap();
        let gap = &s[last..m.start()];
        let charset = c[1].split('*').next().unwrap_or("");
        let bytes = if c[2].eq_ignore_ascii_case("q") { decode_qp(c[3].as_bytes(), true) } else { decode_b64(c[3].as_bytes()) };
        if !(after_word && gap.trim().is_empty()) {
            out.push_str(gap);
        }
        out.push_str(&decode_charset(&bytes, charset).unwrap_or_else(|| raw_text(&bytes)));
        last = m.end();
        after_word = true;
    }
    out.push_str(&s[last..]);
    out
}

/// `[(display name, address)]` of an address header value.
pub fn parse_addresses(v: &str) -> Vec<(String, String)> {
    let mut out = vec![];
    let (mut words, mut quoted, mut addr) = (String::new(), false, None::<String>);
    let mut it = v.chars().peekable();
    let mut depth = 0;
    let mut finish = |words: &mut String, quoted: &mut bool, addr: &mut Option<String>| {
        let name = squeeze(&if *quoted { words.replace('\u{1}', "") } else { decode_words(words) });
        match addr.take() {
            Some(a) => out.push((name, a)),
            None if !name.is_empty() => out.push((String::new(), name)),
            None => {}
        }
        words.clear();
        *quoted = false;
    };
    while let Some(c) = it.next() {
        match c {
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            '"' => {
                let mut q = String::new();
                while let Some(c) = it.next() {
                    match c {
                        '"' => break,
                        '\\' => q.extend(it.next()),
                        c => q.push(c),
                    }
                }
                words.push_str(&decode_words(&q));
                quoted = true;
            }
            '<' => {
                let a: String = it.by_ref().take_while(|c| *c != '>').filter(|c| !c.is_whitespace()).collect();
                addr = Some(a);
            }
            ',' => finish(&mut words, &mut quoted, &mut addr),
            ';' => {}
            c if addr.is_none() => words.push(c),
            _ => {}
        }
    }
    finish(&mut words, &mut quoted, &mut addr);
    out
}

fn format_address(name: &str, addr: &str) -> String {
    if name.is_empty() {
        return addr.to_string();
    }
    if name.contains(|c| "()<>@,:;.\\\"[]".contains(c)) {
        return format!("\"{}\" <{addr}>", name.replace('\\', "\\\\").replace('"', "\\\""));
    }
    format!("{name} <{addr}>")
}

/// An email Date header: the local date and time, and its offset (`None` when it says "-0000" or nothing).
pub fn parse_date(s: &str) -> Option<(civil::DateTime, Option<tz::Offset>)> {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let month = |m: &str| {
        let m = m.to_lowercase();
        MONTHS.iter().position(|x| m == *x || (m.len() > 3 && ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"].iter().any(|f| *f == m && f.starts_with(x))))
    };
    let mut d: Vec<String> = s.split_whitespace().map(String::from).collect();
    let first = d.first()?.clone();
    if first.ends_with(',') || ["mon", "tue", "wed", "thu", "fri", "sat", "sun"].contains(&first.to_lowercase().as_str()) {
        d.remove(0);
    } else if let Some(i) = first.rfind(',') {
        d[0] = first[i + 1..].to_string();
    }
    if d.len() == 3 {
        let p: Vec<String> = d[0].split('-').map(String::from).collect();
        if p.len() == 3 {
            d.splice(0..1, p);
        }
    }
    if d.len() == 4 {
        let s = d[3].clone();
        match s.find('+').or_else(|| s.find('-')) {
            Some(i) if i > 0 => {
                d[3] = s[..i].into();
                d.push(s[i..].into());
            }
            _ => d.push(String::new()),
        }
    }
    if d.len() < 5 {
        return None;
    }
    let (mut dd, mut mm, mut yy, mut tm, mut tz) = (d[0].clone(), d[1].clone(), d[2].clone(), d[3].clone(), d[4].clone());
    if month(&mm).is_none() {
        std::mem::swap(&mut dd, &mut mm);
    }
    let mon = month(&mm)? as i8 + 1;
    if yy.find(':').is_some_and(|i| i > 0) {
        std::mem::swap(&mut yy, &mut tm);
    }
    let yy2 = yy.trim_end_matches(',').to_string();
    yy = yy2;
    if !yy.starts_with(|c: char| c.is_ascii_digit()) {
        std::mem::swap(&mut yy, &mut tz);
    }
    let tm = tm.trim_end_matches(',');
    let t: Vec<&str> = if tm.contains(':') { tm.split(':').collect() } else { tm.split('.').collect() };
    if !(2..=3).contains(&t.len()) {
        return None;
    }
    let num = |s: &str| s.parse::<i16>().ok();
    let mut y = num(&yy)?;
    if y < 100 {
        y += if y > 68 { 1900 } else { 2000 };
    }
    let sec = if t.len() == 3 { num(t[2])? } else { 0 };
    let dt = civil::DateTime::new(y, mon, num(dd.trim_end_matches(','))? as i8, num(t[0])? as i8, num(t[1])? as i8, sec as i8, 0).ok()?;
    let tz = tz.to_uppercase();
    let named = [("UT", 0), ("UTC", 0), ("GMT", 0), ("Z", 0), ("AST", -400), ("ADT", -300), ("EST", -500), ("EDT", -400), ("CST", -600), ("CDT", -500), ("MST", -700), ("MDT", -600), ("PST", -800), ("PDT", -700)];
    let off = named.iter().find(|n| n.0 == tz).map(|n| n.1).or_else(|| tz.parse::<i32>().ok().filter(|o| *o != 0 || !tz.starts_with('-')));
    let off = off.map(|o| (o / 100) * 3600 + (o % 100) * 60).map(tz::Offset::from_seconds).transpose().ok()?;
    Some((dt, off))
}

/// The instant of a Date header; `naive` is the zone for dates that do not say theirs.
pub fn date_instant(s: &str, naive: &tz::TimeZone) -> Option<Timestamp> {
    let (dt, off) = parse_date(s)?;
    match off {
        Some(o) => o.to_timestamp(dt).ok(),
        None => dt.to_zoned(naive.clone()).ok().map(|z| z.timestamp()),
    }
}

pub fn strip_owned(s: &str) -> String {
    strip(s).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        assert_eq!(decode_words("=?utf-8?q?Jos=C3=A9?= =?utf-8?b?IE3DvGxsZXI=?= x"), "José Müller x");
        assert_eq!(decode_words("a =?iso-8859-1?Q?caf=E9_b?= c"), "a café b c");
    }

    #[test]
    fn dates() {
        let utc = tz::TimeZone::UTC;
        for (s, w) in [
            ("Thu, 24 Dec 2026 14:00:00 +0530", "2026-12-24T08:30:00Z"),
            ("24 Dec 2026 14:00 GMT", "2026-12-24T14:00:00Z"),
            ("Thu, 24 Dec 26 14:00:05 -0500 (EST)", "2026-12-24T19:00:05Z"),
            ("24 Dec 2026 14:00:00 -0000", "2026-12-24T14:00:00Z"),
        ] {
            assert_eq!(date_instant(s, &utc).unwrap().to_string(), w);
        }
        assert!(date_instant("yesterday", &utc).is_none());
    }

    /// Cases written by Python (tests/golden_mail.py).
    #[test]
    fn same_as_python() {
        let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!("../tests/golden_mail.json")).unwrap();
        let mut bad = vec![];
        for c in &cases {
            let m = parse(&decode_b64(c["raw"].as_str().unwrap().as_bytes()));
            let body = m.text_body().and_then(|p| p.content());
            let got = [m.addresses("from"), m.text("subject"), body.map(|b| b.trim_end().to_string())];
            for (g, k) in got.iter().zip(["from", "subject", "body"]) {
                if g.as_deref() != c[k].as_str().map(str::trim_end) {
                    bad.push(format!("{k}: {g:?} != {:?}", c[k]));
                }
            }
        }
        assert!(bad.is_empty(), "{} of {}:\n{}", bad.len(), cases.len(), bad[..bad.len().min(12)].join("\n"));
    }
}
