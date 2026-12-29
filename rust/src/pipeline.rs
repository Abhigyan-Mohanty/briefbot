//! The brief, as map -> reduce.
//!
//! MAP     every personal email and every note is digested ONCE into a few structured items
//!         ({type, what, date, time, who, amount}) by a small schema-constrained request, and cached by
//!         content hash in .cache/digests.json. A nightly refresh only digests mail that is new since the last one.
//! GUARD   every date, time, amount and name in an item must appear in its source; failures are flagged or dropped.
//! REDUCE  code sorts, groups and renders the sections; one tiny optional LLM call drops items that repeat
//!         another one (cached too). Newsletters / FYI are rule-based: no LLM at all.
use crate::backend::Backend;
use crate::common::*;
use crate::fetch::Doc;
use crate::llm::{self, message, Ask};
use crate::pyjson::{dumps, dumps_utf8, loads, py_str, str_repr};
use crate::pytext::{head, is_space, strip};
use crate::stats::Live;
use crate::tune::Tune;
use jiff::civil::Date;
use regex::Regex;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;
use std::time::Instant;

const TYPES: [&str; 4] = ["event", "deadline", "action", "info"];
const PLACEHOLDERS: [&str; 11] = ["", "n/a", "na", "none", "null", "unknown", "-", "not specified", "not given", "tbd", "\0"];

// ---------------------------------------------------------------- digest cache

pub fn load_digests() -> Obj {
    match read_json(&DIGESTS) {
        Some(Value::Object(m)) => m,
        _ => Obj::new(),
    }
}

fn save_digests(cache: &mut Obj) -> Res<()> {
    let cutoff = iso(&(now_local() - days(365)));
    cache.retain(|_, v| v.get("used").and_then(Value::as_str).unwrap_or("9") >= cutoff.as_str());
    at(&CACHE_DIR, std::fs::create_dir_all(&*CACHE_DIR))?;
    let mut text = String::from("{");
    for (i, (k, v)) in cache.iter().enumerate() {
        text += if i > 0 { ", " } else { "" };
        text += &dumps_utf8(&json!(k));
        text += ": ";
        text += &dumps_utf8(v);
    }
    text.push('}');
    write_private(&DIGESTS, &text)
}

// ---------------------------------------------------------------- map inputs

pub fn email_input(m: &Obj) -> String {
    let t = msg_time(m);
    let body = annotate_dates(s(m, "body"), &t, true);
    format!(
        "Mailbox: {}\nSent: {}\nFrom: {}\nSubject: {}\nText: {}",
        s(m, "source"), t.strftime("%a %Y-%m-%d %H:%M"), s(m, "from"), annotate_dates(s(m, "subject"), &t, true),
        if body.is_empty() { "(no text, only the subject)" } else { &body }
    )
}

/// One thing to digest: an email or a note.
pub struct Job {
    pub note: bool,
    pub label: String,
    pub text: String,
    pub src: String,
    sent: Dt,
    /// The message's key in the mail cache ("" for notes).
    msg: String,
    pub key: String,
}
impl Job {
    pub fn email(m: &Obj) -> Self {
        Job { note: false, label: head(s(m, "subject"), 40).into(), text: email_input(m), src: s(m, "source").into(), sent: msg_time(m), msg: s(m, "key").into(), key: String::new() }
    }
    fn of_note(d: &Doc) -> Self {
        let text = format!("Note: {} (last edited {})\n{}", d.name, d.time.strftime("%a %Y-%m-%d"), annotate_dates(&d.text, &d.time, true));
        Job { note: true, label: head(&d.name, 40).into(), text, src: format!("notes: {}", d.name), sent: d.time.clone(), msg: String::new(), key: String::new() }
    }
    fn kind(&self) -> &'static str {
        if self.note { "note" } else { "email" }
    }
}

pub fn jobs_for(msgs: &[Obj], docs: &[Doc]) -> Vec<Job> {
    msgs.iter().filter(|m| !yes(m, "bulk")).map(Job::email).chain(docs.iter().map(Job::of_note)).collect()
}

/// What the map stage sends for one kind of input.
struct MapPrompt {
    system: String,
    grammar: Option<String>,
    max_tokens: &'static str,
}

// ---------------------------------------------------------------- map

/// Validate the model's JSON. Returns the good items, or what is wrong.
fn parse_items(text: &str) -> Result<Vec<Value>, String> {
    let data = loads(text).map_err(|e| format!("invalid JSON ({e})"))?;
    let items = data["items"].as_array().ok_or("no items list")?;
    let mut good = vec![];
    for it in items {
        let f = |k: &str| it.get(k).map(py_str).unwrap_or_default();
        if !it["type"].as_str().is_some_and(|t| TYPES.contains(&t)) || strip(&f("what")).is_empty() {
            continue;
        }
        let mut out = Obj::new();
        for k in ["type", "what", "date", "time", "who", "amount"] {
            let v = f(k);
            let v = strip(&v);
            let no_amount = k == "amount" && !v.contains(|c| ('1'..='9').contains(&c)); // "EUR 0", "Rs" alone: no real amount
            if !no_amount && !PLACEHOLDERS.contains(&v.to_lowercase().as_str()) {
                out.insert(k.into(), v.into());
            }
        }
        good.push(Value::Object(out));
    }
    Ok(good)
}

#[derive(Default, Clone)]
pub struct Stats {
    pub jobs: usize,
    pub cached: usize,
    pub digested: usize,
    pub failed: usize,
    pub items: usize,
    pub flagged: usize,
}
impl Stats {
    pub fn json(&self) -> Obj {
        let Value::Object(m) = json!({"jobs": self.jobs, "cached": self.cached, "digested": self.digested, "failed": self.failed}) else { unreachable!() };
        m
    }
}

pub type Digests = HashMap<String, Value>;
pub fn items_of(e: Option<&Value>) -> &[Value] {
    e.and_then(|e| e["items"].as_array()).map(|a| a.as_slice()).unwrap_or(&[])
}

/// Digest every job, from the cache where possible.
pub fn run_map(tune: &Tune, jobs: &mut [Job], backend: &mut Backend, live: &Live, rebuild: bool, use_cache: bool) -> Res<(Digests, Stats)> {
    let mut cache = if use_cache { load_digests() } else { Obj::new() };
    let mut out = Digests::new();
    let stamp = iso(&now_local());
    let schema = tune.schema("map")?;
    let schema_text = dumps(&schema);
    let prompts = [
        MapPrompt { system: tune.text("map", "prompt")?, grammar: tune.grammar("map", "grammar")?, max_tokens: "max_tokens" },
        MapPrompt { system: tune.text("map", "note_prompt")?, grammar: tune.grammar("map", "note_grammar")?, max_tokens: "note_max_tokens" },
    ];
    let mut todo = vec![];
    for (i, j) in jobs.iter_mut().enumerate() {
        let p = &prompts[j.note as usize];
        j.key = sha(&[j.kind(), &p.system, &schema_text, p.grammar.as_deref().unwrap_or("None"), &j.text]);
        match cache.get_mut(&j.key) {
            Some(e) if !rebuild && e.get("items").is_some() => {
                e["used"] = json!(stamp);
                out.insert(j.key.clone(), e.clone());
            }
            _ => todo.push(i),
        }
    }
    let mut stats = Stats { jobs: jobs.len(), cached: jobs.len() - todo.len(), ..Default::default() };
    if todo.is_empty() {
        if use_cache {
            save_digests(&mut cache)?;
        }
        return Ok((out, stats));
    }
    backend.ensure()?;
    log(format!("digesting {} new item(s) ({} from the digest cache)", todo.len(), stats.cached));
    for (i, p) in prompts.iter().enumerate() {
        // leave a cache checkpoint after each shared system prompt
        if todo.iter().any(|&t| jobs[t].note as usize == i) {
            if let Err(e) = llm::template_prefix(tune, &p.system).and_then(|t| llm::warm_prefix(tune, &t, None)) {
                log(format!("prefix not cached ({e})"));
            }
        }
    }
    live.begin("map", todo.len());
    let mut each = || -> Res<()> {
        for &t in &todo {
            let (j, p) = (&jobs[t], &prompts[jobs[t].note as usize]);
            live.next(&j.label);
            let t0 = Instant::now();
            let ask = Ask { schema: Some(&schema), grammar: p.grammar.as_deref(), max_tokens: tune.stage("map").get(p.max_tokens), ..Default::default() };
            let (text, _) = llm::chat(tune, "map", &[message("system", &p.system), message("user", &j.text)], live, ask)?;
            let items = parse_items(&text);
            let mut entry = json!({
                "kind": j.kind(), "src": j.src, "in": j.text, "items": items.as_deref().unwrap_or(&[]), "model": tune.model_name(),
                "ms": t0.elapsed().as_millis() as u64, "made": stamp, "used": stamp,
            });
            if let Err(e) = items {
                stats.failed += 1;
                log(format!("digest failed for {}: {e}", str_repr(&j.label)));
                entry["error"] = json!(e); // not cached: retried next run
            } else {
                stats.digested += 1;
                cache.insert(j.key.clone(), entry.clone());
            }
            out.insert(j.key.clone(), entry);
        }
        Ok(())
    };
    let done = each();
    live.end();
    if use_cache {
        save_digests(&mut cache)?;
    }
    done?;
    Ok((out, stats))
}

// ---------------------------------------------------------------- hallucination guard

/// Python's idea of a word character.
const WORD: &str = r"[\p{L}\p{N}_]";

fn matches(pattern: String, text: &str) -> bool {
    thread_local! { static SEEN: RefCell<HashMap<String, Regex>> = RefCell::new(HashMap::new()); }
    SEEN.with_borrow_mut(|c| c.entry(pattern).or_insert_with_key(|p| Regex::new(p).expect("pattern")).is_match(text))
}

/// Without commas and blanks.
fn digits(t: &str) -> String {
    t.chars().filter(|c| *c != ',' && !is_space(*c)).collect()
}

/// The source text in the forms the guard needs.
pub struct Source<'a> {
    text: &'a str,
    low: String,
    plain: String,
}
impl<'a> Source<'a> {
    pub fn new(text: &'a str) -> Self {
        Source { text, low: text.to_lowercase(), plain: digits(text) }
    }

    /// Is the date written in the source (resolved relative dates are written as ISO by annotate_dates)?
    fn has_date(&self, d: Date) -> bool {
        if self.text.contains(&d.to_string()) {
            return true;
        }
        let name = |f: &str| d.strftime(f).to_string().to_lowercase();
        let months = format!("({}|{})", name("%b"), name("%B"));
        let (day, mon) = (d.day(), d.month());
        [
            format!(r"\b0?{day}(st|nd|rd|th)?\s*(of\s+)?{months}\b"),
            format!(r"\b{months}\.?\s*0?{day}(st|nd|rd|th)?\b"),
            format!(r"\b0?{day}[/.-]0?{mon}\b"),
            format!(r"\b0?{mon}/0?{day}\b"),
        ]
        .into_iter()
        .any(|p| matches(p, &self.low))
    }

    fn has_time(&self, t: &str) -> bool {
        let num = |x: &str| strip(x).parse::<u32>().ok();
        let Some((h, m)) = t.split_once(':').and_then(|(h, m)| Some((num(h)?, num(m)?))) else { return false };
        if matches(format!(r"\b0?{h}[:.]{m:02}\b"), &self.low) {
            return true;
        }
        let (h12, ap) = (if h % 12 == 0 { 12 } else { h % 12 }, if h < 12 { "am" } else { "pm" });
        let mins = format!("[:.]{m:02}");
        let mins = if m == 0 { format!("({mins})?") } else { mins };
        matches(format!(r"\b{h12}{mins}\s*{ap}\b"), &self.low) || (h == 12 && m == 0 && self.low.contains("noon"))
    }

    fn has_numbers(&self, t: &str) -> bool {
        static R: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d[\d,]*(?:\.\d+)?").unwrap());
        static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^20\d\d$").unwrap());
        R.find_iter(t).all(|n| {
            let d = digits(n.as_str());
            d.chars().count() < 2 || self.plain.contains(&d) || YEAR.is_match(n.as_str())
        })
    }

    fn has_name(&self, who: &str) -> bool {
        static R: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{L}\p{Nl}\p{No}]{3,}").unwrap());
        let mut words = R.find_iter(who).peekable();
        if words.peek().is_none() {
            return self.low.contains(&who.to_lowercase());
        }
        words.any(|w| self.low.contains(&w.as_str().to_lowercase()))
    }
}

/// Names of the fields whose value isn't found in the source text.
pub fn guard(it: &Value, src: &Source) -> Vec<&'static str> {
    let f = |k: &str| it[k].as_str().filter(|v| !v.is_empty());
    let wrong = [
        ("date", f("date").is_some_and(|d| !iso_date(d).is_some_and(|d| src.has_date(d)))),
        ("time", f("time").is_some_and(|t| !src.has_time(t))),
        ("amount", f("amount").is_some_and(|t| !src.has_numbers(t))),
        ("what", f("what").is_some_and(|t| !src.has_numbers(t))),
        ("who", f("who").is_some_and(|w| !src.has_name(w))),
    ];
    wrong.into_iter().filter(|w| w.1).map(|w| w.0).collect()
}

fn iso_date(t: &str) -> Option<Date> {
    let b = t.as_bytes();
    if b.len() == 10 && b[4] == b'-' && b[7] == b'-' || b.len() == 8 && b.iter().all(u8::is_ascii_digit) {
        return t.parse().ok();
    }
    None
}

// ---------------------------------------------------------------- reduce

/// An item with where it came from.
struct Item {
    v: Value,
    src: String,
    note: bool,
    sent: Dt,
    d: Option<Date>,
    bad: Vec<&'static str>,
    words: BTreeSet<String>,
}
impl Item {
    fn f(&self, k: &str) -> &str {
        self.v[k].as_str().unwrap_or("")
    }
    fn is(&self, kind: &str) -> bool {
        self.f("type") == kind
    }
    /// " 16:00", if it has a time.
    fn time(&self) -> String {
        if self.f("time").is_empty() { String::new() } else { format!(" {}", self.f("time")) }
    }
}

/// Items with provenance, cleaned, guarded and de-duplicated exactly.
fn collect(digests: &Digests, jobs: &[Job], tune: &Tune) -> Vec<Item> {
    static WORDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("{WORD}{{3,}}")).unwrap());
    let mode = tune.stage("reduce")["guard"].as_str().unwrap_or("flag");
    let (mut items, mut seen): (Vec<Item>, _) = (vec![], HashSet::new());
    for j in jobs {
        let list = items_of(digests.get(&j.key));
        if list.is_empty() {
            continue;
        }
        let source = Source::new(&j.text);
        for it in list {
            let mut v = it.clone();
            let sent = j.sent.date();
            let d = v["date"].as_str().and_then(iso_date).filter(|d| {
                let away = (*d - sent).get_days();
                (-60..=400).contains(&away)
            });
            if d.is_none() {
                v.as_object_mut().map(|m| m.shift_remove("date"));
            }
            let bad = if mode == "off" { vec![] } else { guard(&v, &source) };
            if !bad.is_empty() && mode == "drop" {
                continue;
            }
            let low = v["what"].as_str().unwrap_or("").to_lowercase();
            let words: BTreeSet<String> = WORDS.find_iter(&low).map(|w| w.as_str().into()).collect();
            let new = Item { v, src: j.src.clone(), note: j.note, sent: j.sent.clone(), d, bad, words };
            let key = (new.is("event") || new.is("deadline"), new.f("date").to_string(), new.words.iter().cloned().collect::<Vec<_>>().join(" "));
            // the same fact from the same email under another type (small models do this): keep the first
            let same = !new.words.is_empty()
                && items.iter().any(|o| {
                    o.src == new.src && o.sent == new.sent && o.f("date") == new.f("date") && new.words.intersection(&o.words).count() >= (new.words.len() / 2).max(1)
                });
            if !same && seen.insert(key) {
                items.push(new);
            }
        }
    }
    items
}

pub fn item_line(it: &Value, src: &str) -> String {
    let f = |k: &str| it[k].as_str().unwrap_or("");
    let when = match (f("date"), f("time")) {
        ("", _) => "undated".into(),
        (d, "") => d.to_string(),
        (d, t) => format!("{d} {t}"),
    };
    let who = if f("who").is_empty() { String::new() } else { format!(" — {}", f("who")) };
    format!("({when}) {}: {}{who} [{src}]", f("type"), f("what"))
}

/// One small request: which items repeat an earlier one? Cached by the item list.
fn llm_dedupe(tune: &Tune, items: Vec<Item>, backend: &mut Backend, live: &Live) -> Res<Vec<Item>> {
    if items.len() < 2 || !crate::pyjson::truthy(&tune.stage("reduce")["llm_dedupe"]) {
        return Ok(items);
    }
    let listing = items.iter().enumerate().map(|(i, it)| format!("{}. {}", i + 1, item_line(&it.v, &it.src))).collect::<Vec<_>>().join("\n");
    let system = tune.text("reduce", "prompt")?;
    let key = format!("reduce:{}", sha(&[&system, &listing]));
    let mut cache = load_digests();
    let number = |v: &Value| v.as_i64().or_else(|| v.as_str()?.trim().parse().ok()).filter(|n| (1..=items.len() as i64).contains(n));
    let drop: BTreeSet<i64> = if let Some(e) = cache.get(&key) {
        e["drop"].as_array().into_iter().flatten().filter_map(number).collect()
    } else {
        backend.ensure()?;
        live.begin("reduce", 1);
        live.next("dedupe");
        let (schema, grammar) = (tune.schema("reduce"), tune.grammar("reduce", "grammar"));
        let answer = || -> Res<BTreeSet<i64>> {
            let (schema, grammar) = (schema?, grammar?);
            let ask = Ask { schema: Some(&schema), grammar: grammar.as_deref(), ..Default::default() };
            let (text, _) = llm::chat(tune, "reduce", &[message("system", &system), message("user", &listing)], live, ask)?;
            Ok(loads(&text)?["drop"].as_array().into_iter().flatten().filter_map(number).collect())
        };
        let got = answer();
        live.end();
        let mut drop = match got {
            Ok(d) => d,
            Err(e) => {
                log(format!("dedupe skipped ({e})"));
                return Ok(items);
            }
        };
        if drop.len() > items.len() / 2 {
            // a small model going wild: keep everything
            log(format!("dedupe wanted to drop {} of {} items; ignored", drop.len(), items.len()));
            drop.clear();
        }
        cache.insert(key, json!({"drop": drop, "used": iso(&now_local())}));
        save_digests(&mut cache)?;
        drop
    };
    if !drop.is_empty() {
        log(format!("dropped {} repeated item(s)", drop.len()));
    }
    Ok(items.into_iter().enumerate().filter(|(i, _)| !drop.contains(&(*i as i64 + 1))).map(|x| x.1).collect())
}

// ---------------------------------------------------------------- render

fn render_item(it: &Item, lead: &str, tail: &str) -> String {
    let mut line = format!("- {lead}[{}] {}", it.src, it.f("what"));
    let amount = it.f("amount");
    if !amount.is_empty() && !digits(it.f("what")).contains(&digits(amount)) {
        line += &format!(" · {amount}");
    }
    if !it.f("who").is_empty() {
        line += &format!(" — {}", it.f("who"));
    }
    line += tail;
    if !it.bad.is_empty() {
        line += &format!(" ⚠ unverified: {}", it.bad.join(", "));
    }
    line
}

fn sender_name(t: &str) -> String {
    static R: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"^\s*"?([^"<]+?)"?\s*<"#).unwrap());
    let name = R.captures(t).map_or(t, |c| c.get(1).unwrap().as_str());
    head(strip(name), 40).into()
}

fn render(items: &[Item], msgs: &[Obj], digests: &Digests, jobs: &[Job], now: &Dt, cfg: &Obj, tune: &Tune) -> String {
    let today = now.date();
    let (mut coming, mut actions, mut important, mut notes) = (vec![], vec![], vec![], vec![]);
    for it in items {
        match it.d {
            Some(d) if it.is("event") || it.is("deadline") => {
                if d >= today {
                    coming.push((d, it)); // else: already happened
                }
            }
            _ if it.note => notes.push(it),
            _ if it.is("action") || it.is("deadline") => actions.push(it),
            _ => important.push(it),
        }
    }
    coming.sort_by_key(|(d, it)| (*d, if it.f("time").is_empty() { "99:99".to_string() } else { it.f("time").into() }));
    actions.sort_by_key(|it| (it.d.is_none(), it.d));
    important.sort_by(|a, b| b.sent.timestamp().cmp(&a.sent.timestamp()));
    let sections: [(&str, Vec<String>); 5] = [
        ("Coming up", coming.iter().map(|(d, it)| render_item(it, &format!("({}){} {}", day(*d), it.time(), if it.is("deadline") { "due · " } else { "" }), "")).collect()),
        ("Action items", actions.iter().map(|it| render_item(it, "", &it.d.map_or(String::new(), |d| format!(", by ({}){}", day(d), it.time())))).collect()),
        ("Important", important.iter().map(|it| render_item(it, "", "")).collect()),
        ("From my notes", notes.iter().map(|it| render_item(it, &it.d.map_or(String::new(), |d| format!("({}) ", day(d))), "")).collect()),
        ("FYI", fyi(msgs, digests, jobs, cfg, tune)),
    ];
    let show = |(name, lines): &(&str, Vec<String>)| format!("### {name}\n{}", if lines.is_empty() { "Nothing.".into() } else { lines.join("\n") });
    sections.iter().map(show).collect::<Vec<_>>().join("\n\n")
}

/// Newsletters and notifications, plus personal mail with nothing to report, collapsed per mailbox.
fn fyi(msgs: &[Obj], digests: &Digests, jobs: &[Job], cfg: &Obj, tune: &Tune) -> Vec<String> {
    let n = tune.stage("reduce")["fyi_senders"].as_u64().unwrap_or(6) as usize;
    let quiet: HashSet<&str> = jobs.iter().filter(|j| !j.note && items_of(digests.get(&j.key)).is_empty()).map(|j| j.msg.as_str()).collect();
    let mut out = vec![];
    for (name, ms) in by_mailbox(msgs, cfg) {
        let (bulk, other): (Vec<&Obj>, Vec<&Obj>) = ms.into_iter().partition(|m| yes(m, "bulk"));
        let other = other.into_iter().filter(|m| quiet.contains(s(m, "key"))).collect();
        for (label, group) in [("newsletters/notifications", bulk), ("other mail, nothing to act on", other)] {
            if group.is_empty() {
                continue;
            }
            let names: Vec<String> = group.iter().take(n).map(|m| format!("{} ({})", sender_name(s(m, "from")), head(s(m, "subject"), 50))).collect();
            let more = if group.len() > n { format!("; +{} more", group.len() - n) } else { String::new() };
            out.push(format!("- [{name}] {} {label}: {}{more}", group.len(), names.join("; ")));
        }
    }
    out
}

/// The brief's Markdown body plus stats for the note's header line.
pub fn build_brief(tune: &Tune, msgs: &[Obj], docs: &[Doc], now: &Dt, cfg: &Obj, backend: &mut Backend, live: &Live, use_cache: bool) -> Res<(String, Stats)> {
    let mut jobs = jobs_for(msgs, docs);
    let (digests, mut stats) = run_map(tune, &mut jobs, backend, live, false, use_cache)?;
    let items = llm_dedupe(tune, collect(&digests, &jobs, tune), backend, live)?;
    stats.items = items.len();
    stats.flagged = items.iter().filter(|it| !it.bad.is_empty()).count();
    Ok((render(&items, msgs, &digests, &jobs, now, cfg, tune), stats))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_finds_what_is_not_in_the_source() {
        let src = Source::new("Fee of Rs 4,500 due 11th December at 4 pm, tell Meera. Offsite 2026-12-18, noon.");
        let bad = |v: Value| guard(&v, &src);
        assert!(bad(json!({"what": "Pay 4500", "date": "2026-12-11", "time": "16:00", "amount": "Rs 4500", "who": "Meera"})).is_empty());
        assert!(bad(json!({"what": "Offsite", "date": "2026-12-18", "time": "12:00"})).is_empty());
        assert_eq!(bad(json!({"what": "Pay 77", "date": "2026-12-12", "time": "16:30", "amount": "Rs 5500", "who": "Rahul"})), ["date", "time", "amount", "what", "who"]);
        assert_eq!(bad(json!({"what": "Plan 2027", "date": "soon", "time": "late"})), ["date", "time"]);
    }

    #[test]
    fn items_are_checked() {
        let got = parse_items(r#"{"items": [{"type": "action", "what": " Pay ", "amount": "EUR 0", "who": "N/A", "x": 1}, {"type": "zz", "what": "a"}, {"type": "info", "what": " "}, 5]}"#).unwrap();
        assert_eq!(got, [json!({"type": "action", "what": "Pay"})]);
        assert_eq!(parse_items("[]").unwrap_err(), "no items list");
        assert!(parse_items("{").unwrap_err().starts_with("invalid JSON"));
        assert_eq!(sender_name("\"Lee, Ann\" <a@b.c>"), "Lee, Ann");
    }
}
