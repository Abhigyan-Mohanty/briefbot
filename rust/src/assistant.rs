//! The personal assistant behind `brief chat` / `brief ask`: context, keyword retrieval, and the saved
//! prompt cache that makes start-up instant.
use crate::common::*;
use crate::fetch::{fetch_quietly, last_errors, load_cache, read_docs, recent, Doc};
use crate::llm::{self, message, Cancel, Proc};
use crate::phone;
use crate::pyjson::{dumps, str_repr};
use crate::pytext::head;
use crate::tune::Tune;
use jiff::civil::Date;
use regex::Regex;
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

const STOPWORDS: &str = "the and for are was were been you your what when where who which how does did any have has with \
    from about this that there their them its please tell show list give all can could would should will mail \
    mails email emails message messages inbox week some get got need know";

const SYNONYMS: [(&str, &[&str]); 7] = [
    ("pay", &["fee", "due", "invoice", "payment", "bill"]),
    ("payment", &["fee", "due", "invoice"]),
    ("meeting", &["meet", "call", "seminar"]),
    ("flight", &["booking", "airport", "departs"]),
    ("deadline", &["due", "eod", "by"]),
    ("trip", &["travel", "flight", "booking"]),
    ("money", &["fee", "invoice", "inr"]),
];

const EMAILS_MARK: &str = "=== EMAILS:"; // warm_cache leaves a cache checkpoint at the start of these sections
const NOTES_MARK: &str = "=== NOTES:";

/// What the assistant sees: `brief chat --context MODE`, /context MODE in chat, [stage.chat] context in tune.toml.
#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Plain,
    Notes,
    All,
    /// Handled by agent.rs, not llama-server.
    Agent,
}
pub const MODES: [(Mode, &str, &str); 4] = [
    (Mode::Plain, "plain", "just the model, no mail or notes"),
    (Mode::Notes, "notes", "your notes folder"),
    (Mode::All, "all", "your mail and notes"),
    (Mode::Agent, "agent", "the phone agent: it can use tools on the phone"),
];

impl Mode {
    pub fn find(name: &str) -> Option<Mode> {
        let name = match name {
            "none" | "chat" => "plain",
            "note" => "notes",
            "mail" | "mails" | "email" => "all",
            "phone" => "agent",
            n => n,
        };
        MODES.iter().find(|m| m.1 == name).map(|m| m.0)
    }
    pub fn check(name: &str) -> Res<Mode> {
        Mode::find(name).map_or_else(|| quit(format!("context must be one of plain, notes, all, agent, not {}", str_repr(name))), Ok)
    }
    pub fn name(self) -> &'static str {
        MODES.iter().find(|m| m.0 == self).unwrap().1
    }
    pub fn about(self) -> &'static str {
        MODES.iter().find(|m| m.0 == self).unwrap().2
    }
    /// Is its context big enough to keep in a saved prompt cache?
    fn cached(self) -> bool {
        matches!(self, Mode::Notes | Mode::All)
    }
}

// ---------------------------------------------------------------- context

/// One email or note passage that a question can be matched with.
pub struct Entry {
    mail: Option<Obj>,
    mailbox: String,
    name: String,
    text: String,
    head: String,
    body: String,
}

fn chunks(text: &str) -> Vec<String> {
    const SIZE: usize = 600;
    let (mut out, mut cur) = (vec![], String::new());
    for para in text.split("\n\n") {
        if !cur.is_empty() && cur.chars().count() + para.chars().count() > SIZE {
            out.push(std::mem::take(&mut cur));
        }
        cur = crate::pytext::strip(&format!("{cur}\n\n{para}")).into();
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn note_corpus(docs: &[Doc]) -> Vec<Entry> {
    let one = |d: &Doc, c: String| Entry { mail: None, mailbox: String::new(), name: d.name.clone(), head: d.name.to_lowercase(), body: c.to_lowercase(), text: c };
    docs.iter().flat_map(|d| chunks(&annotate_dates(&d.text, &d.time, false)).into_iter().map(|c| one(d, c)).collect::<Vec<_>>()).collect()
}

fn instructions(tune: &Tune, key: &str, cfg: &Obj) -> Res<String> {
    Ok(tune.text("chat", key)?.replace("{who}", &text_or(cfg, "your_name", "the user")))
}

/// (system prompt, what questions are matched with)
type Context = (String, Vec<Entry>);

fn context_for(mode: Mode, cfg: &Obj, now: &Dt, tune: &Tune) -> Res<Context> {
    match mode {
        Mode::Agent => Ok((String::new(), vec![])), // the phone agent has its own instructions and tools
        // no mail, no notes: the instructions and today's date (changes once a day)
        Mode::Plain => Ok((format!("{}\n\nToday is {}.", instructions(tune, "plain_prompt", cfg)?, now.strftime("%A %d %b %Y")), vec![])),
        Mode::Notes => notes_context(cfg, now, tune),
        Mode::All => assistant_context(cfg, now, tune),
    }
}

/// The notes folder only: each note's text (most recently edited first, within INDEX_BUDGET chars, shared
/// out evenly), plus keyword retrieval over all of it per question.
fn notes_context(cfg: &Obj, now: &Dt, tune: &Tune) -> Res<Context> {
    let dir = docs_dir(cfg);
    let docs = read_docs(&dir);
    let mut lines = vec![instructions(tune, "notes_prompt", cfg)?, String::new(), format!("{NOTES_MARK} files in {}, most recently edited first ===", dir.display())];
    let share = INDEX_BUDGET / docs.len().max(1);
    for d in &docs {
        let body = annotate_dates(&d.text, &d.time, false);
        let start = head(&body, share);
        let more = if start.len() < body.len() { " …(more in the file; ask about it)" } else { "" };
        lines.extend([format!("--- {} (edited {}) ---", d.name, fmt(&d.time, "%a %d %b")), format!("{}{more}", start.trim_end()), String::new()]);
    }
    if docs.is_empty() {
        lines.extend(["(none: the folder is empty or has no readable files)".into(), String::new()]);
    }
    lines.push("=== STATUS ===".into());
    lines.extend(week_header(now));
    Ok((lines.join("\n"), note_corpus(&docs)))
}

/// Context "all" (mail and notes).
///
/// Ordered so that during a day the prompt only grows at the end, which lets llama-server reuse its cache
/// (see warm_cache): fixed instructions, this week's brief, every email oldest first (new mail is appended),
/// notes, then a short status block with the date and counts. The window start and the per-mailbox length
/// cap move only at midnight, so new mail never changes earlier lines.
pub fn assistant_context(cfg: &Obj, now: &Dt, tune: &Tune) -> Res<Context> {
    let today = midnight(now);
    let since = (&today - days(7)).min(week_of(now).0);
    let msgs = recent(&load_cache()?, &since);
    let dir = docs_dir(cfg);
    let docs = read_docs(&dir);
    let note = note_path(&notes_dir(cfg), now);
    let errors = last_errors();

    let mut lines = vec![
        instructions(tune, "prompt", cfg)?,
        String::new(),
        "=== THIS WEEK'S BRIEF (you wrote it at the last refresh) ===".into(),
        if note.exists() { crate::pytext::strip(&read_text(&note)?).into() } else { "(not written yet)".into() },
        String::new(),
        format!("{EMAILS_MARK} every email since {}, one line each, oldest first, mailbox in brackets ===", since.strftime("%a %d %b")),
    ];
    let groups = by_mailbox(&msgs, cfg);
    let mut names: Vec<String> = sources(cfg).into_iter().map(source_name).collect();
    names.extend(groups.iter().map(|g| g.0.clone()).filter(|n| !names.contains(n)).collect::<Vec<_>>());
    let share = INDEX_BUDGET / names.len().max(1);
    let (mut shown, mut status): (Vec<&Obj>, Vec<String>) = (vec![], vec![]);
    for name in &names {
        let none = vec![];
        let ms = groups.iter().find(|g| g.0 == *name).map_or(&none, |g| &g.1); // newest first
        let (new, old): (Vec<&Obj>, Vec<&Obj>) = ms.iter().partition(|m| msg_time(m) >= today);
        let mut keep = new; // today's mail is always listed (it is appended)
        let mut used = 0;
        for m in old {
            // older mail fills this mailbox's share
            let n = email_entry(m, false).chars().count();
            if used + n > share {
                break;
            }
            keep.push(m);
            used += n;
        }
        let hidden = ms.len() - keep.len();
        shown.extend(keep);
        let mut line = format!("- {name}: {} emails ({} newsletters)", ms.len(), ms.iter().filter(|m| yes(m, "bulk")).count());
        if hidden > 0 {
            line += &format!("; {hidden} older ones not listed (ask about them by name or topic)");
        }
        if let Some(p) = errors.iter().find_map(|e| e.strip_prefix(&format!("{name}:"))) {
            line += &format!(". Last fetch failed ({}), so this may be out of date", p.trim());
        }
        status.push(line);
    }
    let some = |v: Vec<String>| if v.is_empty() { vec!["(none)".to_string()] } else { v };
    shown.sort_by_cached_key(|m| msg_time(m).timestamp());
    lines.extend(some(shown.iter().map(|m| format!("- [{}] {}", s(m, "source"), &email_entry(m, false)[2..])).collect()));
    lines.extend([String::new(), format!("{NOTES_MARK} files in {} ===", dir.display())]);
    lines.extend(some(docs.iter().map(|d| format!("- {} (edited {}): {}…", d.name, d.time.strftime("%a %d %b"), head(&d.text, 150).replace('\n', " "))).collect()));
    lines.extend([String::new(), "=== STATUS ===".into()]);
    lines.extend(week_header(now));
    lines.push("Mailboxes:".into());
    lines.extend(status);

    let mut corpus: Vec<Entry> = msgs
        .into_iter()
        .map(|m| {
            let t = msg_time(&m);
            Entry {
                mailbox: s(&m, "source").into(), name: String::new(), text: String::new(),
                head: format!("{} {} {} {}", s(&m, "source"), s(&m, "from"), s(&m, "subject"), t.strftime("%a %d %b")).to_lowercase(),
                body: annotate_dates(s(&m, "body"), &t, false).to_lowercase(),
                mail: Some(m),
            }
        })
        .collect();
    corpus.extend(note_corpus(&docs));
    Ok((lines.join("\n"), corpus))
}

/// Pick the emails and note passages most relevant to the question (keyword scoring, no extra model).
fn retrieve(question: &str, corpus: &[Entry], now: &Dt, cfg: &Obj, mode: Mode) -> String {
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[a-z0-9@._-]{3,}").unwrap());
    static DAY: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"\b(today|tonight|tomorrow|{})\b", WEEKDAYS.join("|"))).unwrap());
    let q = question.to_lowercase();
    let mut terms: HashSet<String> = WORD.find_iter(&q).map(|w| w.as_str().to_string()).filter(|w| !STOPWORDS.split_whitespace().any(|s| s == w)).collect();
    for word in DAY.find_iter(&q) {
        // "wednesday (Wed 09 Dec)" -> "09 dec"
        let dated = annotate_dates(word.as_str(), now, false);
        terms.extend(dated.split_once('(').and_then(|(_, d)| d.trim_end_matches(')').get(4..)).map(str::to_lowercase));
    }
    let boxes: HashSet<String> = sources(cfg).iter().map(|x| s(x, "name").to_lowercase()).filter(|n| !n.is_empty() && q.contains(n)).collect();
    terms.retain(|t| !boxes.contains(t)); // a mailbox name filters, it shouldn't score
    for t in terms.clone() {
        if let Some((_, more)) = SYNONYMS.iter().find(|x| x.0 == t) {
            terms.extend(more.iter().map(|x| x.to_string()));
        }
    }
    let in_boxes = |e: &Entry| boxes.is_empty() || boxes.contains(&e.mailbox.to_lowercase());
    let mut scored: Vec<(usize, &Entry)> = corpus
        .iter()
        .filter(|e| e.mail.is_none() || in_boxes(e)) // "anything from NCBS?" -> only NCBS
        .map(|e| (terms.iter().map(|t| 3 * e.head.matches(t.as_str()).count() + e.body.matches(t.as_str()).count()).sum(), e))
        .filter(|x| x.0 > 0)
        .collect();
    scored.sort_by_key(|x| std::cmp::Reverse(x.0));
    let mut emails: Vec<&Obj> = scored.iter().filter_map(|x| x.1.mail.as_ref()).take(TOP_EMAILS).collect();
    if emails.is_empty() {
        // general question: newest personal emails
        emails = corpus.iter().filter(|e| in_boxes(e)).filter_map(|e| e.mail.as_ref()).filter(|m| !yes(m, "bulk")).take(4).collect();
    }
    let title = if mode == Mode::Notes { "Relevant notes for this question:" } else { "Relevant emails and notes for this question:" };
    let mut out = vec![title.to_string()];
    out.extend(emails.iter().map(|m| format!("[{}] {}", s(m, "source"), &email_entry(m, true)[2..])));
    out.extend(scored.iter().filter(|x| x.1.mail.is_none()).take(TOP_NOTES).map(|(_, e)| format!("[note: {}] {}", e.name, e.text)));
    if out.len() > 1 {
        out.join("\n")
    } else {
        format!("{title} none found.")
    }
}

// ---------------------------------------------------------------- the assistant

struct Inner {
    mode: Mode,
    tune: Arc<Tune>,
    sig: Option<(Mode, Date, Vec<(PathBuf, SystemTime)>)>,
    context: Arc<Context>,
    /// question -> text sent for it (see with_context)
    attached: Vec<(String, String)>,
    /// Stops the current warm_cache.
    cancel: Arc<Cancel>,
    warming: Option<Arc<Mutex<Option<JoinHandle<()>>>>>,
}

/// Holds the assistant context and rebuilds it when what it uses (mail, notes, the weekly note, the date) changes.
pub struct Assistant {
    cfg: Arc<Obj>,
    x: Mutex<Inner>,
    prep: Mutex<Option<JoinHandle<Res<()>>>>,
    prep_what: &'static str,
    prep_log: Arc<Mutex<Vec<String>>>,
}

pub fn say(msg: &str) {
    println!("{msg}");
    flush();
}

impl Assistant {
    /// In the background: fetch mail while the model loads, then prepare the context. Questions wait
    /// for this (wait_started), so `brief chat` can take your question while it runs.
    pub fn start(cfg: &Arc<Obj>, tune: &Arc<Tune>, mode: Mode, proc: Option<Arc<Proc>>, fetch: bool, quiet: bool) -> Arc<Self> {
        let fetch = fetch && mode == Mode::All;
        let x = Inner { mode, tune: tune.clone(), sig: None, context: Arc::new((String::new(), vec![])), attached: vec![], cancel: Arc::default(), warming: None };
        let a = Arc::new(Assistant {
            cfg: cfg.clone(), x: Mutex::new(x), prep: Mutex::new(None), prep_log: Arc::default(),
            prep_what: if fetch { "fetching mail and loading the model" } else { "loading the model" },
        });
        let me = a.clone();
        let run = move || {
            buffer_log(quiet.then(|| me.prep_log.clone()));
            if fetch {
                fetch_quietly(&me.cfg)?;
            }
            llm::wait_for_server(proc.as_ref())?;
            me.get().map(drop)
        };
        *lock(&a.prep) = Some(std::thread::spawn(run));
        a
    }

    pub fn wait_started(&self) -> Res<()> {
        let Some(t) = lock(&self.prep).take() else { return Ok(()) };
        if !t.is_finished() {
            say(&format!("(still {}...)", self.prep_what));
        }
        let done = t.join().unwrap_or_else(|_| fail("internal error"));
        for line in std::mem::take(&mut *lock(&self.prep_log)) {
            log(line);
        }
        done
    }

    pub fn mode(&self) -> Mode {
        lock(&self.x).mode
    }
    pub fn tune(&self) -> Arc<Tune> {
        lock(&self.x).tune.clone()
    }
    pub fn set_tune(&self, t: &Arc<Tune>) {
        lock(&self.x).tune = t.clone();
    }
    /// The model restarted with an empty cache: prepare the context again.
    pub fn invalidate(&self) {
        lock(&self.x).sig = None;
    }
    /// Switch what the assistant sees; the next question uses the new context. Stops reading the old
    /// context into the model (that can take minutes), so the model is free at once.
    pub fn set_mode(&self, mode: Mode) {
        let mut x = lock(&self.x);
        (x.mode, x.sig) = (mode, None);
        x.attached.clear();
        x.cancel.set();
    }

    fn signature(&self, mode: Mode) -> (Mode, Date, Vec<(PathBuf, SystemTime)>) {
        let now = now_local();
        let mut files = vec![];
        if mode == Mode::All {
            files.extend([CACHE.clone(), ERRORS.clone(), note_path(&notes_dir(&self.cfg), &now)]);
        }
        if mode.cached() {
            files.extend(walk(&docs_dir(&self.cfg)));
        }
        (mode, now.date(), files.into_iter().filter(|f| f.exists()).map(|f| (f.clone(), mtime(&f))).collect())
    }

    pub fn get(&self) -> Res<Arc<Context>> {
        let mut x = lock(&self.x);
        let sig = self.signature(x.mode);
        if x.sig.as_ref() != Some(&sig) {
            x.context = Arc::new(context_for(x.mode, &self.cfg, &now_local(), &x.tune)?);
            x.sig = Some(sig);
            x.cancel.set(); // an older context still being read in is out of date
            x.cancel = Arc::default();
            x.warming = None;
            if x.mode.cached() {
                // plain: a few hundred tokens, not worth a saved cache
                let (tune, context, cancel) = (x.tune.clone(), x.context.clone(), x.cancel.clone());
                let run = move || {
                    if let Err(e) = warm_cache(&tune, &context.0, &cancel) {
                        log(format!("assistant cache not prepared: {e}"));
                    }
                };
                x.warming = Some(Arc::new(Mutex::new(Some(std::thread::spawn(run)))));
            }
        }
        Ok(x.context.clone())
    }

    /// Read the context in while you type.
    pub fn get_early(self: &Arc<Self>) {
        let me = self.clone();
        std::thread::spawn(move || {
            if let Err(e) = me.get() {
                log(e.to_string());
            }
        });
    }

    /// Wait for the cache update to finish, so a question reuses it instead of racing it.
    pub fn ready(&self) {
        let w = lock(&self.x).warming.clone();
        if let Some(t) = w.and_then(|w| lock(&w).take()) {
            if !t.is_finished() {
                say("(reading the assistant's context into the model first...)");
            }
            let _ = t.join();
        }
    }

    /// Our system prompt first; retrieved mail/notes attached to the latest question (none in "plain" mode).
    ///
    /// `attached` remembers what was sent for each question. Earlier questions in a conversation are resent
    /// exactly as the model first read them, so the conversation so far stays a prefix of llama-server's cache
    /// and a follow-up only costs its own tokens (otherwise everything after the system prompt is re-read).
    pub fn with_context(&self, history: &[Value], q: &str, context: &Context) -> Vec<Value> {
        let mut x = lock(&self.x);
        let (system, corpus) = context;
        if x.mode != Mode::Plain {
            let now = now_local();
            let text = format!("{}\n\n(Now: {})\nQuestion: {q}", retrieve(q, corpus, &now, &self.cfg, x.mode), now.strftime("%a %d %b %H:%M"));
            x.attached.retain(|a| a.0 != q);
            x.attached.push((q.into(), text));
            if x.attached.len() > 500 {
                x.attached.remove(0);
            }
        }
        let sent = |m: &Value| {
            let was = m["content"].as_str().unwrap_or("");
            match x.attached.iter().find(|a| m["role"] == "user" && a.0 == was) {
                Some(a) => message("user", &a.1),
                None => m.clone(),
            }
        };
        let mut msgs = vec![message("system", system)];
        msgs.extend(history.iter().map(sent));
        msgs.push(sent(&message("user", q)));
        msgs
    }
}

// ---------------------------------------------------------------- the saved prompt cache

/// The chat-template text of the system turn, cut at the start of the email list, at the notes,
/// and at its end (plus the user-turn header): each a prefix of the next. Works with any chat template.
fn prompt_stages(tune: &Tune, system: &str) -> Res<Vec<String>> {
    let full = llm::template_prefix(tune, system)?;
    let Some(start) = full.find(system) else { return fail("the chat template changes the system prompt") };
    let mut out: Vec<String> = [EMAILS_MARK, NOTES_MARK].iter().filter_map(|m| system.find(m)).filter(|c| *c > 0).map(|c| full[..start + c].into()).collect();
    out.push(full);
    Ok(out)
}

/// The saved caches, oldest first.
fn saved_caches() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = list(&SLOTS).into_iter().filter(|p| p.extension().is_some_and(|e| e == "bin")).collect();
    v.sort_by_cached_key(|p| mtime(p));
    v
}

/// Put the assistant's system prompt in llama-server's cache and save it to disk; later starts restore
/// it in a second instead of re-reading all the mail (minutes on this CPU).
///
/// Hybrid models (Qwen3.5, LFM2) can only resume from cache checkpoints, which llama-server makes just
/// before the end of each request. So the prompt is fed in stages (to the email list, to the notes, to the
/// end) to leave a checkpoint at each boundary, starting from the last saved cache: new mail, which is
/// appended to the email list, then costs only the new lines instead of the whole prompt.
///
/// cancel: when set (e.g. /context switched away), stop at once and save nothing.
pub fn warm_cache(tune: &Tune, system: &str, cancel: &Cancel) -> Res<()> {
    match warm(tune, system, cancel) {
        Err(Fail::Cancelled) => Ok(()),
        r => r,
    }
}

fn warm(tune: &Tune, system: &str, cancel: &Cancel) -> Res<()> {
    static ONE: Mutex<()> = Mutex::new(());
    let hash = tune.launch_hash();
    // the saved cache only fits the model and launch flags it was made with
    let digest: String = Sha1::digest(format!("{hash}{system}")).iter().take(8).map(|b| format!("{b:02x}")).collect();
    let name = digest + ".bin";
    at(&SLOTS, fs::create_dir_all(&*SLOTS))?;
    let restore = |f: &Path| -> Res<()> {
        phone::slot_needed(tune, f)?; // phone backend: make sure the phone has it
        llm::post(tune, "/slots/0?action=restore", &json!({"filename": name_of(f)}), None).map(drop)
    };
    // One llama-server can be shared by several `brief` processes (nightly refresh, chat). Without a
    // lock across them, one's restore wipes the other's half-built cache and both start over.
    let _one = lock(&ONE);
    let lockf = SLOTS.join(".lock");
    let held = at(&lockf, fs::OpenOptions::new().append(true).create(true).open(&lockf))?;
    if !flock(&held, false) {
        log("another brief process is preparing the assistant; waiting for it...");
        while !flock(&held, false) {
            if cancel.wait(Duration::from_millis(250)) {
                return Err(Fail::Cancelled);
            }
        }
    }
    let file = SLOTS.join(&name);
    if file.exists() {
        // possibly just saved by that other process
        match restore(&file) {
            Ok(()) => {
                log("assistant ready (cached context restored)");
                return Ok(());
            }
            Err(e) => log(format!("cache restore failed ({e}); rebuilding")),
        }
    }
    let t0 = Instant::now();
    let meta = SLOTS.join(".models.json"); // slot file -> launch hash, so we never restore another model's cache
    let mut owners = match read_json(&meta) {
        Some(Value::Object(m)) => m,
        _ => Obj::new(),
    };
    // the last context: everything up to the first change is reused
    if let Some(last) = saved_caches().into_iter().rev().find(|f| s(&owners, &name_of(f)) == hash) {
        if let Err(e) = restore(&last) {
            log(format!("previous cache not restored ({e})"));
        }
    }
    log(format!("reading the assistant's context into the model (~{} tokens; unchanged parts are reused)...", system.chars().count() / 4));
    let mut read = 0;
    for prefix in prompt_stages(tune, system)? {
        read += llm::warm_prefix(tune, &prefix, Some(cancel))?; // cancelled: nothing is saved
    }
    llm::post(tune, "/slots/0?action=save", &json!({"filename": name}), None)?;
    phone::slot_pulled(tune, &file)?; // phone backend: keep the local mirror these checks use
    owners.insert(name, json!(hash));
    let mut all = saved_caches();
    all.truncate(all.len().saturating_sub(2)); // keep the 2 newest (~240 MB each)
    for old in all {
        at(&old, fs::remove_file(&old))?;
        phone::slot_removed(tune, &name_of(&old))?;
        owners.shift_remove(&name_of(&old));
    }
    at(&meta, fs::write(&meta, dumps(&json!(owners))))?;
    log(format!("assistant ready ({:.0}s, read {read} new tokens)", t0.elapsed().as_secs_f64()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retrieval() {
        let now = from_iso("2026-12-09T12:00:00+05:30").unwrap();
        let cfg = json!({"source": [{"name": "NCBS"}, {"name": "Gmail"}]}).as_object().unwrap().clone();
        let mail = |b: &str, subject: &str, body: &str| Entry {
            mail: Some(crate::common::make_msg(b, "x@y.z", subject, Some(&now), false, body, "")), mailbox: b.into(), name: String::new(), text: String::new(),
            head: format!("{b} {subject}").to_lowercase(), body: body.to_lowercase(),
        };
        let corpus = [mail("Gmail", "Hostel fee", "due soon"), mail("NCBS", "Seminar", "on 10 dec"), mail("NCBS", "Other", "nothing")];
        let got = |q: &str| retrieve(q, &corpus, &now, &cfg, Mode::All);
        assert_eq!(got("When should I pay?").lines().count(), 3);
        assert!(got("anything tomorrow?").contains("Seminar") && !got("anything tomorrow?").contains("Other"));
        assert!(!got("news from ncbs").contains("Hostel"));
        assert_eq!(retrieve("x", &[], &now, &cfg, Mode::Notes), "Relevant notes for this question: none found.");
    }

    #[test]
    fn passages() {
        let p = "word ".repeat(80);
        assert_eq!(chunks(&format!("{p}\n\n{p}\n\nshort")).len(), 2);
        assert!(chunks("").is_empty());
    }
}
