//! Paths, errors, logging, dates and other small helpers shared by every module.
use crate::pyjson::{self, py_str, truthy};
use crate::pytext::strip;
use jiff::tz::TimeZone;
use jiff::{civil, SignedDuration, Zoned};
use regex::Regex;
use serde_json::{Map, Value};
use sha1::{Digest, Sha1};
use std::cell::RefCell;
use std::fmt::{self, Write as _};
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

/// The project folder: $BRIEF_ROOT, else the folder above this program that holds tune.toml and prompts/.
pub static ROOT: LazyLock<PathBuf> = LazyLock::new(|| {
    let up = || {
        let exe = std::env::current_exe().and_then(|p| p.canonicalize()).ok()?;
        exe.ancestors().skip(1).find(|d| d.join("prompts").is_dir() && (d.join("tune.toml").exists() || d.join("config.toml").exists())).map(PathBuf::from)
    };
    let root = std::env::var_os("BRIEF_ROOT").map(PathBuf::from).or_else(up).unwrap_or_else(|| concat!(env!("CARGO_MANIFEST_DIR"), "/..").into());
    root.canonicalize().unwrap_or(root)
});
macro_rules! paths { ($($name:ident = $rel:expr;)*) => { $(pub static $name: LazyLock<PathBuf> = LazyLock::new(|| ROOT.join($rel));)* } }
paths! {
    CONFIG = "config.toml"; // mail sources and folders
    TUNE = "tune.toml"; // every LLM knob
    CACHE_DIR = ".cache";
    CACHE = ".cache/mail.json";
    DIGESTS = ".cache/digests.json"; // per-email / per-note digests, cached by content hash
    PROFILES = "profiles"; // browser sign-ins for web sources
    LOGS = "logs";
    RUNS = "logs/runs.jsonl"; // one line per run: config hash, tokens, speeds, durations
    SLOTS = ".cache/slots"; // saved prompt caches: instant assistant start-up
    ERRORS = ".cache/errors.json"; // last fetch problems, shown to the assistant
}
pub const UNIT: &str = "brief"; // systemd user units: brief.service + brief.timer

pub const MAX_MESSAGES: usize = 100; // newest N per IMAP source per fetch
pub const GMAIL_PAGES: usize = 4; // x50 rows
pub const BODY_CHARS: usize = 400; // excerpt per personal email; newsletters get one line
pub const DOC_CHARS: usize = 4_000; // per document
pub const KEEP_DAYS: i64 = 21; // mail cache retention
pub const INDEX_BUDGET: usize = 12_000; // chars of the one-line-per-email index in the assistant's prompt
pub const TOP_EMAILS: usize = 5; // retrieved and attached per question
pub const TOP_NOTES: usize = 2;

pub const WEEKDAYS: [&str; 7] = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];

pub type Obj = Map<String, Value>;
/// A local time that keeps the offset it was made with.
pub type Dt = Zoned;

/// What went wrong: (kind of error, text). The kind is shown for failed mail sources.
#[derive(Debug, Clone)]
pub enum Fail {
    Err(&'static str, String),
    /// A mail source needs `brief login`.
    Login(String),
    /// Bad arguments or settings: the program ends with this message.
    Exit(String),
    Cancelled,
}
pub type Res<T> = Result<T, Fail>;

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Fail::Err(_, t) | Fail::Login(t) | Fail::Exit(t) => f.write_str(t),
            Fail::Cancelled => f.write_str("cancelled"),
        }
    }
}
impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Self {
        Fail::Err(io_kind(&e), io_text(&e))
    }
}
/// From the IMAP client: the server's refusal, or a connection problem.
impl From<Box<dyn std::error::Error + Send + Sync>> for Fail {
    fn from(e: Box<dyn std::error::Error + Send + Sync>) -> Self {
        match e.downcast::<io::Error>() {
            Ok(e) => (*e).into(),
            Err(e) => Fail::Err("error", e.to_string()),
        }
    }
}
impl From<serde_json::Error> for Fail {
    fn from(e: serde_json::Error) -> Self {
        Fail::Err("JSONDecodeError", e.to_string())
    }
}
pub fn fail<T>(t: impl Into<String>) -> Res<T> {
    Err(Fail::Err("RuntimeError", t.into()))
}
pub fn quit<T>(t: impl Into<String>) -> Res<T> {
    Err(Fail::Exit(t.into()))
}

pub fn io_text(e: &io::Error) -> String {
    let t = e.to_string();
    match e.raw_os_error() {
        Some(n) => format!("[Errno {n}] {}", t.trim_end_matches(&format!(" (os error {n})"))),
        None if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => "timed out".into(),
        None => t.trim_start_matches("failed to lookup address information: ").into(),
    }
}
fn io_kind(e: &io::Error) -> &'static str {
    use io::ErrorKind::*;
    match e.kind() {
        ConnectionRefused => "ConnectionRefusedError",
        ConnectionReset => "ConnectionResetError",
        TimedOut | WouldBlock => "TimeoutError",
        NotFound => "FileNotFoundError",
        PermissionDenied => "PermissionError",
        InvalidData => "SSLError",
        _ => "OSError",
    }
}
/// An io result about a file, with its name in the error.
pub fn at<T>(p: &Path, r: io::Result<T>) -> Res<T> {
    r.map_err(|e| Fail::Err(io_kind(&e), format!("{}: {}", io_text(&e), pyjson::str_repr(&p.to_string_lossy()))))
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------- output

/// Text for stdout. A closed pipe (`brief status | head`) is not an error.
pub fn put(t: fmt::Arguments, end: &str) {
    let mut o = io::stdout().lock();
    let _ = o.write_fmt(t).and_then(|_| o.write_all(end.as_bytes()));
}
pub fn flush() {
    let _ = io::stdout().flush();
}

thread_local! { static LOG_BUFFER: RefCell<Option<Arc<Mutex<Vec<String>>>>> = const { RefCell::new(None) }; }
type Hook = Arc<dyn Fn(&str) + Send + Sync>;
static LOG_HOOK: Mutex<Option<Hook>> = Mutex::new(None);

/// Log lines of this thread are kept in `to` instead of being printed (start-up work in `brief chat`).
pub fn buffer_log(to: Option<Arc<Mutex<Vec<String>>>>) {
    LOG_BUFFER.set(to);
}
/// Set by the live stats panel so log lines don't tear it.
pub fn set_log_hook(h: Option<Hook>) {
    *lock(&LOG_HOOK) = h;
}

pub fn log(msg: impl AsRef<str>) {
    hold_if_quitting();
    let msg = msg.as_ref();
    if let Some(b) = LOG_BUFFER.with_borrow(|b| b.clone()) {
        return lock(&b).push(msg.into());
    }
    let hook = lock(&LOG_HOOK).clone();
    match hook {
        Some(h) => h(&format!("[brief] {msg}")),
        None => eprint_line(&format!("[brief] {msg}")),
    }
}
pub fn eprint_line(t: &str) {
    let _ = writeln!(io::stderr(), "{t}");
}

/// Desktop notification when running unattended (nightly timer).
pub fn notify(msg: &str) {
    hold_if_quitting();
    if !io::stdout().is_terminal() {
        let _ = run(&["notify-send", "-a", "Briefer", "Briefer", msg], 10);
    }
}

static QUITTING: AtomicBool = AtomicBool::new(false);
pub fn set_quitting() {
    QUITTING.store(true, Ordering::SeqCst);
}
/// Once a signal has started the clean-up, other threads must not report the failures it causes.
pub fn hold_if_quitting() {
    if QUITTING.load(Ordering::SeqCst) && !crate::cleanup::on_signal_thread() {
        loop {
            std::thread::park();
        }
    }
}

// ---------------------------------------------------------------- programs

pub struct Done {
    pub ok: bool,
    pub code: i32,
    pub out: String,
    pub err: String,
}
impl Done {
    /// What a failed program had to say.
    pub fn why(&self) -> &str {
        strip(if self.err.is_empty() { &self.out } else { &self.err })
    }
}

/// Runs a program without input, for at most `secs` seconds.
pub fn run<S: AsRef<str>>(argv: &[S], secs: u64) -> Res<Done> {
    let mut c = Command::new(argv[0].as_ref());
    c.args(argv[1..].iter().map(|a| a.as_ref()));
    let shown = || format!("[{}]", argv.iter().map(|a| pyjson::str_repr(a.as_ref())).collect::<Vec<_>>().join(", "));
    run_command(c, &shown, argv[0].as_ref(), secs)
}
pub fn shell(cmd: &str, secs: u64) -> Res<Done> {
    let mut c = Command::new("/bin/sh");
    c.args(["-c", cmd]);
    run_command(c, &|| pyjson::str_repr(cmd), "/bin/sh", secs)
}

fn run_command(mut c: Command, shown: &dyn Fn() -> String, name: &str, secs: u64) -> Res<Done> {
    let mut child = at(Path::new(name), c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn())?;
    fn all(mut r: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let mut b = vec![];
            let _ = r.read_to_end(&mut b);
            String::from_utf8_lossy(&b).into_owned()
        })
    }
    let (out, err) = (all(child.stdout.take().unwrap()), all(child.stderr.take().unwrap()));
    let end = Instant::now() + Duration::from_secs(secs);
    let mut pause = Duration::from_micros(500);
    let st = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Fail::Err("TimeoutExpired", format!("Command {} timed out after {secs} seconds", shown())));
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(20));
    };
    let text = |h: std::thread::JoinHandle<String>| h.join().unwrap_or_default();
    Ok(Done { ok: st.success(), code: st.code().unwrap_or(-1), out: text(out), err: text(err) })
}

/// Python's shlex.quote
pub fn sh_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c)) {
        return s.into();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

// ---------------------------------------------------------------- files

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/".into())
}
/// `~` expanded, doubled slashes and `.` parts removed.
pub fn expand(p: &str) -> PathBuf {
    let p = match p.strip_prefix('~') {
        Some(r) if r.is_empty() || r.starts_with('/') => home().join(r.trim_start_matches('/')),
        _ => p.into(),
    };
    p.components().collect()
}
/// A path from tune.toml: relative to the project folder unless absolute.
pub fn rel(path: &str) -> PathBuf {
    ROOT.join(expand(path)).components().collect()
}
pub fn name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}
pub fn list(d: &Path) -> Vec<PathBuf> {
    fs::read_dir(d).map(|r| r.flatten().map(|e| e.path()).collect()).unwrap_or_default()
}
/// Everything below a folder. Links to folders are not followed.
pub fn walk(d: &Path) -> Vec<PathBuf> {
    let (mut out, mut todo) = (vec![], vec![d.to_path_buf()]);
    while let Some(d) = todo.pop() {
        for p in list(&d) {
            if p.is_dir() && !p.is_symlink() {
                todo.push(p.clone());
            }
            out.push(p);
        }
    }
    out.sort();
    out
}
pub fn mtime(p: &Path) -> SystemTime {
    fs::metadata(p).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH)
}
/// Text with all line ends as "\n". Bytes that are not UTF-8 become U+FFFD.
pub fn read_text(p: &Path) -> Res<String> {
    let t = String::from_utf8_lossy(&at(p, fs::read(p))?).into_owned();
    Ok(if t.contains('\r') { t.replace("\r\n", "\n").replace('\r', "\n") } else { t })
}
pub fn read_json(p: &Path) -> Option<Value> {
    pyjson::loads(&fs::read_to_string(p).ok()?).ok()
}
/// Replaces a file that only you may read, in one step.
pub fn write_private(p: &Path, text: &str) -> Res<()> {
    let tmp = p.with_extension("tmp");
    let _ = fs::remove_file(&tmp);
    at(&tmp, fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).and_then(|mut f| f.write_all(text.as_bytes())))?;
    at(p, fs::rename(&tmp, p))
}
pub fn only_mine(p: &Path) -> Res<()> {
    at(p, fs::set_permissions(p, fs::Permissions::from_mode(0o600)))
}
pub fn append_line(p: &Path, line: &str) -> Res<()> {
    at(p, fs::OpenOptions::new().append(true).create(true).open(p).and_then(|mut f| f.write_all(format!("{line}\n").as_bytes())))
}

/// Advisory lock on an open file; false if another process holds it.
pub fn flock(f: &fs::File, shared: bool) -> bool {
    use std::os::fd::AsRawFd;
    let how = if shared { libc::LOCK_SH } else { libc::LOCK_EX };
    // SAFETY: the descriptor is open for as long as `f` lives.
    unsafe { libc::flock(f.as_raw_fd(), how | libc::LOCK_NB) == 0 }
}

// ---------------------------------------------------------------- settings

pub fn load_toml(p: &Path) -> Res<Obj> {
    if !p.exists() {
        return Ok(Obj::new());
    }
    toml::from_str(&read_text(p)?).map_err(|e| Fail::Exit(format!("{}: {}", p.display(), e.to_string().trim_end())))
}
pub fn load_config() -> Res<Obj> {
    load_toml(&CONFIG)
}
/// A text field; "" if it is missing.
pub fn s<'a>(m: &'a Obj, k: &str) -> &'a str {
    m.get(k).and_then(Value::as_str).unwrap_or("")
}
/// A field as text, or this default when it is missing.
pub fn text_or(m: &Obj, k: &str, default: &str) -> String {
    m.get(k).map(py_str).unwrap_or_else(|| default.into())
}
pub fn yes(m: &Obj, k: &str) -> bool {
    m.get(k).is_some_and(truthy)
}
pub fn sources(cfg: &Obj) -> Vec<&Obj> {
    cfg.get("source").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_object).collect()).unwrap_or_default()
}
pub fn source_name(src: &Obj) -> String {
    text_or(src, "name", "?")
}
pub fn notes_dir(cfg: &Obj) -> PathBuf {
    expand(&text_or(cfg, "notes_dir", "~/Desktop/Headlines"))
}
pub fn docs_dir(cfg: &Obj) -> PathBuf {
    expand(&text_or(cfg, "docs_dir", "~/Desktop/Notes"))
}

pub fn sha(parts: &[&str]) -> String {
    let d = Sha1::digest(parts.join("\x1f").as_bytes());
    d.iter().take(8).fold(String::new(), |mut o, b| {
        let _ = write!(o, "{b:02x}");
        o
    })
}

/// 12,345
pub fn commas(n: i64) -> String {
    let d = n.abs().to_string();
    let mut out = String::from(if n < 0 { "-" } else { "" });
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}
/// Python's round(x, n)
pub fn round(x: f64, n: usize) -> f64 {
    format!("{x:.n$}").parse().unwrap_or(x)
}

// ---------------------------------------------------------------- dates

/// The same instant with today's offset fixed, so that adding days is plain arithmetic.
pub fn fixed(z: &Zoned) -> Dt {
    z.with_time_zone(TimeZone::fixed(z.offset()))
}
pub fn local(t: jiff::Timestamp) -> Dt {
    fixed(&t.to_zoned(TimeZone::system()))
}
pub fn now_local() -> Dt {
    local(jiff::Timestamp::from_second(jiff::Timestamp::now().as_second()).unwrap())
}
pub fn file_time(p: &Path) -> Dt {
    local(mtime(p).try_into().unwrap_or_default())
}
pub fn days(n: i64) -> SignedDuration {
    SignedDuration::from_hours(24 * n)
}
pub fn iso(t: &Dt) -> String {
    let us = t.microsecond() as i32 + t.millisecond() as i32 * 1000;
    let frac = if us > 0 { format!(".{us:06}") } else { String::new() };
    format!("{}{frac}{}", t.strftime("%Y-%m-%dT%H:%M:%S"), t.strftime("%:z"))
}
pub fn from_iso(t: &str) -> Option<Dt> {
    let p = jiff::fmt::temporal::Pieces::parse(t).ok()?;
    let when = p.date().to_datetime(p.time().unwrap_or_else(civil::Time::midnight));
    match p.to_numeric_offset() {
        Some(o) => when.to_zoned(TimeZone::fixed(o)).ok(),
        None => when.to_zoned(TimeZone::system()).ok().map(|z| fixed(&z)),
    }
}
pub fn fmt(t: &Dt, f: &str) -> String {
    t.strftime(f).to_string()
}
/// "Wed 09 Dec"
pub fn day(d: civil::Date) -> String {
    d.strftime("%a %d %b").to_string()
}
pub fn midnight(t: &Dt) -> Dt {
    t.date().to_zoned(t.time_zone().clone()).unwrap()
}

/// Monday 00:00 and Sunday of this week.
pub fn week_of(now: &Dt) -> (Dt, Dt) {
    let mon = midnight(&(now - days(now.weekday().to_monday_zero_offset() as i64)));
    let sun = &mon + days(6);
    (mon, sun)
}
/// The whole week, or the last 7 days if that's longer.
pub fn window_start(now: &Dt) -> Dt {
    (now - days(7)).min(week_of(now).0)
}
pub fn note_path(dir: &Path, now: &Dt) -> PathBuf {
    let w = now.date().iso_week_date();
    let (mon, sun) = week_of(now);
    dir.join(format!("{}-W{:02} ({} - {}).md", w.year(), w.week(), mon.strftime("%b %d"), sun.strftime("%b %d")))
}

/// 'by Wednesday' -> 'by Wednesday (Wed 09 Dec)' (or '(2026-12-09)' with iso), relative to when the
/// text was written. Small models get this arithmetic wrong surprisingly often, so do it in code.
pub fn annotate_dates(text: &str, at: &Dt, iso: bool) -> String {
    static R: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"(?i)\b(today|tonight|tomorrow|{})\b", WEEKDAYS.join("|"))).unwrap());
    let d0 = at.date();
    let mut out = String::with_capacity(text.len() + 32);
    let mut from = 0;
    for m in R.find_iter(text) {
        let before = &text.as_bytes()[..m.start()];
        if before.len() >= 5 && before[before.len() - 5..].eq_ignore_ascii_case(b"next ") {
            continue;
        }
        let word = m.as_str().to_lowercase();
        let ahead = match word.as_str() {
            "today" | "tonight" => 0,
            "tomorrow" => 1,
            w => {
                let Some(i) = WEEKDAYS.iter().position(|x| *x == w) else { continue };
                (i as i64 - d0.weekday().to_monday_zero_offset() as i64).rem_euclid(7)
            }
        };
        let d = d0.saturating_add(jiff::Span::new().days(ahead));
        out.push_str(&text[from..m.end()]);
        let _ = write!(out, " ({})", if iso { d.to_string() } else { day(d) });
        from = m.end();
    }
    out.push_str(&text[from..]);
    out
}

pub fn week_header(now: &Dt) -> [String; 2] {
    let next: Vec<String> = (1..8).map(|i| fmt(&(now + days(i)), "%A = %d %b")).collect();
    [format!("TODAY: {}", now.strftime("%A %d %b %Y")), format!("NEXT 7 DAYS: {}", next.join(", "))]
}

// ---------------------------------------------------------------- messages

pub fn is_bulk_sender(t: &str) -> bool {
    static R: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)no-?reply|newsletter|notifications?@|news@|updates?@|mailer|marketing|digest").unwrap());
    R.is_match(t)
}

pub fn make_msg(source: &str, sender: &str, subject: &str, date: Option<&Dt>, bulk: bool, body: &str, uid: &str) -> Obj {
    let date = date.map(iso);
    let ident = if uid.is_empty() { format!("{sender}|{subject}|{}", date.as_deref().unwrap_or("")) } else { uid.into() };
    let v = serde_json::json!({"key": sha(&[&format!("{source}|{ident}")]), "source": source, "from": sender, "subject": subject, "date": date, "bulk": bulk, "body": body});
    let Value::Object(m) = v else { unreachable!() };
    m
}

/// When it was sent, or first seen if it has no date.
pub fn msg_time(m: &Obj) -> Dt {
    let t = if yes(m, "date") { s(m, "date") } else { s(m, "seen") };
    from_iso(t).unwrap_or_else(|| local(jiff::Timestamp::UNIX_EPOCH))
}
/// Newest first.
pub fn newest_first(msgs: &mut [Obj]) {
    msgs.sort_by_cached_key(|m| std::cmp::Reverse(msg_time(m).timestamp()));
}

/// [(mailbox, [msgs])] in config.toml order, in the given order within each.
pub fn by_mailbox<'a>(msgs: &'a [Obj], cfg: &Obj) -> Vec<(String, Vec<&'a Obj>)> {
    let order: Vec<String> = sources(cfg).into_iter().map(source_name).collect();
    let mut groups: Vec<(String, Vec<&Obj>)> = vec![];
    for m in msgs {
        match groups.iter_mut().find(|g| g.0 == s(m, "source")) {
            Some(g) => g.1.push(m),
            None => groups.push((s(m, "source").into(), vec![m])),
        }
    }
    groups.sort_by_key(|g| order.iter().position(|o| *o == g.0).unwrap_or(order.len()));
    groups
}

pub fn email_entry(m: &Obj, body: bool) -> String {
    let t = msg_time(m);
    let when = t.strftime("%a %d %b");
    if yes(m, "bulk") {
        return format!("- [newsletter] {when} | {}: {}", s(m, "from"), s(m, "subject"));
    }
    let line = format!("- sent {when} | From: {} | Subject: {}", s(m, "from"), annotate_dates(s(m, "subject"), &t, false));
    if body && yes(m, "body") {
        format!("{line}\n    {}", annotate_dates(s(m, "body"), &t, false))
    } else {
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        let t = from_iso("2026-12-09T23:30:00+05:30").unwrap(); // a Wednesday
        assert_eq!(annotate_dates("by Wednesday or next Friday, NEXT monday; Sunday", &t, false), "by Wednesday (Wed 09 Dec) or next Friday, NEXT monday; Sunday (Sun 13 Dec)");
        assert_eq!(annotate_dates("tomorrow", &t, true), "tomorrow (2026-12-10)");
        assert_eq!(iso(&t), "2026-12-09T23:30:00+05:30");
        assert_eq!(note_path(Path::new("/n"), &t), Path::new("/n/2026-W50 (Dec 07 - Dec 13).md"));
        assert_eq!(iso(&window_start(&t)), "2026-12-02T23:30:00+05:30");
        assert_eq!(iso(&from_iso("2026-12-09T01:02:03.004+00:00").unwrap()), "2026-12-09T01:02:03.004000+00:00");
    }

    #[test]
    fn small_things() {
        assert_eq!([commas(5), commas(1234), commas(-1234567)], ["5", "1,234", "-1,234,567"]);
        assert_eq!([sh_quote("a b"), sh_quote("x=1"), sh_quote("it's"), sh_quote("")], ["'a b'", "x=1", "'it'\"'\"'s'", "''"]);
        assert_eq!(round(2.675, 2), 2.67);
        assert_eq!(sha(&["a", "b"]).len(), 16);
    }
}
