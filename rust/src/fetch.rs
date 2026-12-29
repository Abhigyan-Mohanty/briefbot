//! Gathering: mail (IMAP, Gmail web, other webmail), the local mail cache, and your notes folder.
use crate::browser::{first, visible, Page};
use crate::common::*;
use crate::imap::Imap;
use crate::mailin::{self, Part};
use crate::pyjson::{dumps, py_str, str_repr, truthy};
use crate::pytext::{head, html_text, is_space, splitlines, squeeze, strip, unescape};
use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use regex::Regex;
use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- credentials

const KEYRING: &str = "loc-briefer";

mod keyring {
    use super::KEYRING;
    use secret_service::blocking::{Collection, SecretService};
    use secret_service::{EncryptionType, Error};
    use std::collections::HashMap;

    fn with<T>(f: impl FnOnce(&Collection) -> Result<T, Error>) -> Result<T, Error> {
        let ss = SecretService::connect(EncryptionType::Dh)?;
        let c = ss.get_default_collection()?;
        if c.is_locked()? {
            c.unlock()?;
        }
        f(&c)
    }
    pub fn get(key: &str) -> Option<String> {
        let found = with(|c| {
            let items = c.search_items(HashMap::from([("service", KEYRING), ("username", key)]))?;
            let Some(it) = items.first() else { return Ok(None) };
            if it.is_locked()? {
                it.unlock()?;
            }
            it.get_secret().map(Some)
        });
        found.ok().flatten().and_then(|b| String::from_utf8(b).ok())
    }
    /// Stored the way Python's keyring does, so either program can read it.
    pub fn set(key: &str, secret: &str) -> Result<(), Error> {
        let about = HashMap::from([("application", "Python keyring library"), ("service", KEYRING), ("username", key)]);
        with(|c| c.create_item(&format!("Password for '{key}' on '{KEYRING}'"), about, secret.as_bytes(), true, "text/plain").map(drop))
    }
}

/// Saves what `brief login` was given.
pub fn remember(name: &str, user: &str, pw: &str) -> Res<()> {
    let save = |k: &str, v: &str| keyring::set(k, v).or_else(|e| fail(format!("the keyring refused the password: {e}")));
    save(&format!("{name}:user"), user)?;
    save(name, pw)
}

/// (user, password) for a source: config.toml first, then your GNOME keyring (`brief login NAME`).
pub fn credentials(src: &Obj) -> Res<(String, String)> {
    let name = source_name(src);
    let mut user = s(src, "user").to_string();
    if user.is_empty() || user.starts_with("you@") {
        user = keyring::get(&format!("{name}:user")).unwrap_or_default();
    }
    let mut pw = src.get("password").map(py_str).unwrap_or_default();
    let cmd = s(src, "password_cmd");
    if !cmd.is_empty() {
        let r = shell(cmd, 120)?;
        if !r.ok {
            return Err(Fail::Err("CalledProcessError", format!("Command {} returned non-zero exit status {}.", str_repr(cmd), r.code)));
        }
        pw = strip(&r.out).into();
    }
    if pw.is_empty() {
        pw = keyring::get(&name).unwrap_or_default();
    }
    Ok((user, pw))
}

fn saved(src: &Obj) -> Res<(String, String)> {
    let (user, pw) = credentials(src)?;
    if user.is_empty() || pw.is_empty() {
        return Err(Fail::Login("no username/password saved".into()));
    }
    Ok((user, pw))
}

// ---------------------------------------------------------------- IMAP

/// The readable text of a mail part: one line, without the quoted thread and with links cut.
fn to_text(part: &Part) -> String {
    static BREAKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<br\s*/?>|</(p|div|tr|li)>").unwrap());
    static QUOTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*On .{5,200} wrote:\s*$").unwrap());
    static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"https?://[^\s\x1c-\x1f]+").unwrap());
    let mut text = part.content().unwrap_or_default();
    if part.is_html() {
        text = html_text(&text, &BREAKS);
    }
    let mut kept = vec![];
    for line in splitlines(&text) {
        if strip(line).starts_with("-----Original Message") || QUOTE.is_match(line) {
            break; // everything below is the quoted thread
        }
        if !line.trim_start_matches(is_space).starts_with('>') {
            kept.push(line);
        }
    }
    squeeze(&LINK.replace_all(&kept.join("\n"), "[link]"))
}

pub fn parse_imap(raw: &[u8], source: &str) -> Obj {
    let m = mailin::parse(raw);
    let date = m.raw("date").and_then(|d| mailin::date_instant(d, &TimeZone::system())).map(local);
    let sender = m.addresses("from").unwrap_or_default();
    let bulk = m.raw("list-unsubscribe").is_some_and(|v| !strip(v).is_empty())
        || is_bulk_sender(&sender)
        || ["bulk", "list", "junk"].contains(&m.text("precedence").unwrap_or_default().to_lowercase().as_str());
    let body = if bulk { None } else { m.text_body().map(to_text) }.unwrap_or_default();
    make_msg(source, &sender, &m.text("subject").unwrap_or_default(), date.as_ref(), bulk, head(&body, BODY_CHARS), m.raw("message-id").unwrap_or(""))
}

/// Read-only IMAP fetch.
pub fn fetch_imap(src: &Obj, since: &Dt) -> Res<Vec<Obj>> {
    let name = source_name(src);
    let (user, pw) = saved(src)?;
    let port = src.get("port").and_then(Value::as_u64).unwrap_or(993) as u16;
    let mut tries = 0;
    let mut imap = loop {
        // wifi may still be reconnecting right after wake-up
        match Imap::connect(s(src, "host"), port, Duration::from_secs(60)) {
            Ok(i) => break i,
            Err(e) if tries == 2 => return Err(e.into()),
            Err(_) => std::thread::sleep(Duration::from_secs(20)),
        }
        tries += 1;
    };
    let msgs = read_folders(&mut imap, src, &name, &user, &pw, since);
    imap.logout();
    msgs
}

fn read_folders(imap: &mut Imap, src: &Obj, name: &str, user: &str, pw: &str, since: &Dt) -> Res<Vec<Obj>> {
    imap.login(user, pw)?;
    let day = since - days(1); // SINCE is date-only, in the server's timezone
    let folders = src.get("folders").cloned().unwrap_or(json!(["INBOX"]));
    let mut msgs = vec![];
    for folder in folders.as_array().into_iter().flatten().map(py_str) {
        if !imap.examine(&format!("\"{folder}\""))? {
            log(format!("{name}: cannot open folder {folder}"));
            continue;
        }
        let ids = imap.search("", &format!("SINCE {}", day.strftime("%d-%b-%Y")))?;
        let ids = &ids[ids.len().saturating_sub(MAX_MESSAGES)..];
        if !ids.is_empty() {
            msgs.extend(imap.fetch("", &ids.join(","), "(BODY.PEEK[]<0.65536>)")?.iter().map(|(_, raw)| parse_imap(raw, name)));
        }
    }
    Ok(msgs)
}

// ---------------------------------------------------------------- web scraping

/// Default selectors for `type = "webmail"`; override any in config.toml.
const ROUNDCUBE: [(&str, &str); 9] = [
    ("row", "#messagelist tbody tr"),
    ("from", ".fromto .adr, .from .adr, td.fromto, td.from"),
    ("subject", ".subject a span, .subject a, td.subject"),
    ("date", ".date"),
    ("snippet", ""),
    ("login_selector", "#rcmloginuser, input[type=password]"),
    ("user_field", "#rcmloginuser, input[name=_user], input[type=email], input[name*=user i]"),
    ("pass_field", "#rcmloginpwd, input[name=_pass], input[type=password]"),
    ("list", "#messagelist"), // present (even if empty) once the inbox has loaded
];
const GMAIL_ROW: &str = "div[role=main] tr.zA";
/// How often to look whether a page is ready.
const LOOK: u64 = 100;

fn read_rows(page: &mut Page, sel: &Value) -> Res<Vec<Value>> {
    let v = page.eval(&format!("({})({sel})", include_str!("rows.js").trim_end()))?;
    Ok(v.as_array().cloned().unwrap_or_default())
}

/// The time shown in a message list.
fn parse_web_date(text: &str, now: &Dt) -> Option<Dt> {
    static NOTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(.*?\)").unwrap());
    static FORMATS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        let part = |c: char| match c {
            'a' => "(?:mon|tue|wed|thu|fri|sat|sun)",
            'b' => "(?P<b>jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)",
            'd' => "(?P<d>3[01]|[12][0-9]|0?[1-9])",
            'm' => "(?P<m>1[0-2]|0?[1-9])",
            'Y' => "(?P<Y>[0-9]{4})",
            'H' => "(?P<H>2[0-3]|[01][0-9]|[0-9])",
            'I' => "(?P<I>1[0-2]|0?[1-9])",
            'M' => "(?P<M>[0-5][0-9]|[0-9])",
            'p' => "(?P<p>am|pm)",
            '.' => r"\.",
            _ => "",
        };
        ["a b d Y I:M p", "a d b Y H:M", "a d b Y I:M p", "a b d Y H:M", "Y-m-d H:M", "d.m.Y H:M", "d/m/Y H:M", "b d Y I:M p"]
            .iter()
            .map(|f| {
                let r: String = f.chars().map(|c| if " :/-".contains(c) { c.to_string() } else { part(c).into() }).collect();
                Regex::new(&format!("(?i)^{r}$")).unwrap()
            })
            .collect()
    });
    static RELATIVE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(today|yesterday|mon|tue|wed|thu|fri|sat|sun)\w*\s+(\d{1,2}):(\d{2})\s*(am|pm)?").unwrap());
    let t = squeeze(&NOTE.replace_all(text, "").replace(',', " "));
    let made = |d: Date, h: i8, m: i8| Some(fixed(&d.to_datetime(Time::new(h, m, 0, 0).ok()?).to_zoned(TimeZone::system()).ok()?));
    for r in FORMATS.iter() {
        let Some(c) = r.captures(&t) else { continue };
        let n = |k: &str| c.name(k).and_then(|v| v.as_str().parse::<i16>().ok());
        let pm = |k: &str| c.name(k).is_some_and(|v| v.as_str().eq_ignore_ascii_case("pm"));
        let month = n("m").or_else(|| {
            let b = c.name("b")?.as_str().to_lowercase();
            "janfebmaraprmayjunjulaugsepoctnovdec".find(&b).map(|i| i as i16 / 3 + 1)
        })?;
        let hour = n("H").or_else(|| Some(n("I")? % 12 + if pm("p") { 12 } else { 0 }))?;
        if let Ok(d) = Date::new(n("Y")?, month as i8, n("d")? as i8) {
            return made(d, hour as i8, n("M")? as i8);
        }
    }
    let c = RELATIVE.captures(&t)?; // Roundcube-style "Today 18:53", "Mon 09:10"
    let (word, mut h, mi) = (c[1].to_lowercase(), c[2].parse::<i8>().ok()?, c[3].parse().ok()?);
    if let Some(ap) = c.get(4) {
        h = h % 12 + if ap.as_str().eq_ignore_ascii_case("pm") { 12 } else { 0 };
    }
    let back = match word.as_str() {
        "today" => 0,
        "yesterday" => 1,
        w => (now.weekday().to_monday_zero_offset() as i64 - WEEKDAYS.iter().position(|d| d.starts_with(w))? as i64).rem_euclid(7),
    };
    made(now.date().saturating_sub(jiff::Span::new().days(back)), h, mi)
}

fn rows_to_msgs(source: &str, rows: &[Value], now: &Dt) -> Vec<Obj> {
    let one = |r: &Value| {
        let f = |k: &str| r[k].as_str().unwrap_or("");
        let (name, addr) = (strip(f("name")), strip(f("email")));
        let either = |a: &str, b: &str| if a.is_empty() { b.to_string() } else { a.to_string() };
        let sender = if !addr.is_empty() && addr != name { format!("{name} <{addr}>") } else { either(name, addr) };
        let date = parse_web_date(f("date"), now);
        make_msg(source, &sender, strip(f("subject")), date.as_ref(), is_bulk_sender(&either(addr, name)), head(strip(f("snippet")), BODY_CHARS), f("id"))
    };
    rows.iter().map(one).collect()
}

/// Reads the inbox list (sender, subject, preview line, date) without opening any
/// message, so nothing gets marked as read.
fn scrape_gmail(src: &Obj, since: &Dt, now: &Dt) -> Res<Vec<Obj>> {
    let name = source_name(src);
    let profile = PROFILES.join(&name);
    if !profile.exists() {
        return Err(Fail::Login(String::new()));
    }
    let sel = json!({"row": GMAIL_ROW, "from": ".yW [email]", "subject": ".bog", "snippet": ".y2", "date": ".xW [title]",
                     "id": "[data-legacy-last-message-id]", "id_attr": "data-legacy-last-message-id"});
    const OLDER: &str = "[...document.querySelectorAll('div[role=button][aria-label=\"Older\"]')].filter(e => { const r = e.getBoundingClientRect(); \
                         return r.width > 0 && r.height > 0 && getComputedStyle(e).visibility === 'visible'; })[0]";
    let mut page = Page::open(&profile)?;
    // the "in:inbox after:2026/12/16" search, form-encoded
    page.goto(&format!("https://mail.google.com/mail/u/0/#search/in%3Ainbox+after%3A{}", (since - days(1)).strftime("%Y%%2F%m%%2F%d")))?;
    let end = Instant::now() + Duration::from_secs(45);
    loop {
        if page.host()?.is_some_and(|h| h != "mail.google.com") {
            return Err(Fail::Login(String::new()));
        }
        if page.has(&format!("{GMAIL_ROW}, div[role=main] td.TC"))? {
            break;
        }
        if Instant::now() > end {
            return fail("mailbox page didn't load (not signed in, or the page layout changed)");
        }
        page.pause(LOOK)?;
    }
    let mut rows = vec![];
    for _ in 0..GMAIL_PAGES {
        let batch = read_rows(&mut page, &sel)?;
        let mark = |b: &[Value]| b.first().map(|r| if truthy(&r["id"]) { r["id"].clone() } else { r["subject"].clone() });
        let top = mark(&batch);
        rows.extend(batch);
        if top.is_none() || !page.check(&format!("(e => !!e && e.getAttribute('aria-disabled') !== 'true')({OLDER})"))? {
            break;
        }
        page.click(OLDER)?;
        let end = Instant::now() + Duration::from_secs(15);
        while Instant::now() < end {
            // wait for the next page to replace the rows
            page.pause(LOOK)?;
            let next = mark(&read_rows(&mut page, &sel)?);
            if next.is_some() && next != top {
                page.pause(300)?; // all of them
                break;
            }
        }
    }
    drop(page);
    Ok(rows_to_msgs(&name, &rows, now))
}

/// Is the inbox showing (true), or the sign-in form (false)?
fn inbox_shows(page: &mut Page, sel: &Value) -> Res<bool> {
    let f = |k: &str| sel[k].as_str().unwrap_or("").to_string();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(30) {
        if page.has(&f("row"))? {
            return Ok(true);
        }
        if page.check(&visible(&first(&f("login_selector"))))? {
            return Ok(false);
        }
        if start.elapsed() > Duration::from_secs(5) && !f("list").is_empty() && page.has(&f("list"))? {
            return Ok(true); // inbox loaded but empty
        }
        page.pause(LOOK)?;
    }
    fail("mailbox page didn't load (the page layout may differ: set row/list selectors)")
}

/// Generic webmail list scraper; defaults fit Roundcube (common for custom-domain mail).
/// Signs in with the saved username/password whenever the login form shows up, because
/// Roundcube-style sessions expire within minutes and can't be kept in a browser profile.
pub fn scrape_webmail(src: &Obj, _since: &Dt, now: &Dt) -> Res<Vec<Obj>> {
    let mut sel = json!({});
    for (k, v) in ROUNDCUBE {
        sel[k] = src.get(k).cloned().unwrap_or(json!(v));
    }
    make_profiles()?;
    let name = source_name(src);
    let mut page = Page::open(&PROFILES.join(&name))?;
    page.goto(s(src, "url"))?;
    if !inbox_shows(&mut page, &sel)? {
        let (user, pw) = saved(src)?;
        let f = |k: &str| sel[k].as_str().unwrap_or("").to_string();
        page.fill(&f("user_field"), &user)?;
        page.fill(&f("pass_field"), &pw)?;
        page.enter()?;
        if !inbox_shows(&mut page, &sel)? {
            return Err(Fail::Login("sign-in was rejected (wrong username or password?)".into()));
        }
    }
    page.pause(1500)?; // let the list finish rendering
    let rows = read_rows(&mut page, &sel)?;
    drop(page);
    Ok(rows_to_msgs(&name, &rows, now))
}

pub fn make_profiles() -> Res<()> {
    use std::os::unix::fs::DirBuilderExt;
    at(&PROFILES, fs::DirBuilder::new().recursive(true).mode(0o700).create(&*PROFILES))
}

// ---------------------------------------------------------------- gathering

pub fn load_cache() -> Res<Obj> {
    if !CACHE.exists() {
        return Ok(Obj::new());
    }
    match crate::pyjson::loads(&read_text(&CACHE)?)? {
        Value::Object(m) => Ok(m),
        _ => Ok(Obj::new()),
    }
}
/// Cached messages from `since` on, newest first.
pub fn recent(cache: &Obj, since: &Dt) -> Vec<Obj> {
    let mut v: Vec<Obj> = cache.values().filter_map(Value::as_object).filter(|m| msg_time(m) >= *since).cloned().collect();
    newest_first(&mut v);
    v
}

fn save_cache(mut cache: Obj, now: &Dt) -> Res<Obj> {
    let cutoff = now - days(KEEP_DAYS);
    cache.retain(|_, m| m.as_object().is_some_and(|m| msg_time(m) >= cutoff));
    at(&CACHE_DIR, fs::create_dir_all(&*CACHE_DIR))?;
    write_private(&CACHE, &dumps(&json!(cache)))?;
    Ok(cache)
}
/// Adds messages to the cache; ones already there keep the time they were first seen.
pub fn add_to_cache(cache: &mut Obj, msgs: Vec<Obj>, now: &Dt) {
    for mut m in msgs {
        let key = s(&m, "key").to_string();
        let seen = cache.get(&key).and_then(|o| o.get("seen")).cloned().unwrap_or_else(|| json!(iso(now)));
        m.insert("seen".into(), seen);
        cache.insert(key, Value::Object(m));
    }
}
pub fn last_errors() -> Vec<String> {
    read_json(&ERRORS).and_then(|v| Some(v.as_array()?.iter().map(py_str).collect())).unwrap_or_default()
}

/// Reads one source, with its login test (`brief login`) or all of them (`fetch_all`).
pub fn fetch_one(src: &Obj, since: &Dt, now: &Dt) -> Res<Vec<Obj>> {
    match src.get("type").map(py_str).as_deref().unwrap_or("imap") {
        "imap" => fetch_imap(src, since),
        "gmail-web" => scrape_gmail(src, since, now),
        "webmail" => scrape_webmail(src, since, now),
        k => Err(Fail::Err("ValueError", format!("unknown type {}", str_repr(k)))),
    }
}
pub fn store(cache: Obj, errors: &[String], now: &Dt) -> Res<Obj> {
    let cache = save_cache(cache, now)?;
    at(&ERRORS, fs::write(&*ERRORS, dumps(&json!(errors))))?;
    Ok(cache)
}

/// Fetch every source (all at once) into the cache. A failing source keeps its cached mail.
/// Returns the messages since `since`, newest first, and what went wrong.
pub fn fetch_all(cfg: &Obj, since: &Dt, now: &Dt) -> Res<(Vec<Obj>, Vec<String>)> {
    let sources = sources(cfg);
    let got: Vec<Res<Vec<Obj>>> = std::thread::scope(|sc| {
        let all: Vec<_> = sources.iter().map(|src| sc.spawn(|| fetch_one(src, since, now))).collect();
        all.into_iter().map(|t| t.join().unwrap_or_else(|_| fail("internal error"))).collect()
    });
    let (mut cache, mut errors) = (load_cache()?, vec![]);
    for (src, got) in sources.into_iter().zip(got) {
        let name = source_name(src);
        match got {
            Ok(msgs) => {
                log(format!("{name}: {} messages", msgs.len()));
                add_to_cache(&mut cache, msgs, now);
            }
            Err(Fail::Login(why)) => errors.push(format!("{name}: {}. Run `brief login {name}`", if why.is_empty() { "not signed in" } else { &why })),
            Err(e) => {
                let kind = if let Fail::Err(k, _) = &e { k } else { "Error" };
                errors.push(format!("{name}: {kind}: {}", e.to_string().lines().next().unwrap_or("")));
            }
        }
    }
    for e in &errors {
        log(e);
    }
    let cache = store(cache, &errors, now)?;
    Ok((recent(&cache, since), errors))
}

pub fn fetch_quietly(cfg: &Obj) -> Res<()> {
    let now = now_local();
    if yes(cfg, "source") {
        log("fetching mail (skip with --no-fetch)...");
        fetch_all(cfg, &window_start(&now), &now)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- notes

pub struct Doc {
    pub name: String,
    pub time: Dt,
    pub text: String,
}

/// None: not a kind of file that can be read.
fn doc_text(p: &Path) -> Res<Option<String>> {
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    Ok(Some(match ext.as_str() {
        "md" | "txt" | "markdown" | "org" | "rst" | "csv" => read_text(p)?,
        "pdf" => run(&["pdftotext", "-l", "20", &p.to_string_lossy(), "-"], 60)?.out,
        "docx" | "odt" => {
            static END: LazyLock<Regex> = LazyLock::new(|| Regex::new("</(w:p|text:p|text:h)>").unwrap());
            static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new("<[^>]+>").unwrap());
            let bad = |e: zip::result::ZipError| Fail::Err("BadZipFile", e.to_string());
            let mut z = zip::ZipArchive::new(std::io::BufReader::new(at(p, fs::File::open(p))?)).map_err(bad)?;
            let mut xml = vec![];
            z.by_name(if ext == "docx" { "word/document.xml" } else { "content.xml" }).map_err(bad)?.read_to_end(&mut xml)?;
            unescape(&TAG.replace_all(&END.replace_all(&String::from_utf8_lossy(&xml), "\n"), ""))
        }
        _ => return Ok(None),
    }))
}

/// Documents in the notes folder, most recently edited first.
pub fn read_docs(dir: &Path) -> Vec<Doc> {
    static BLANKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t]+").unwrap());
    static GAPS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n\s*\n+").unwrap());
    let hidden = |p: &Path| p.strip_prefix(dir).is_ok_and(|r| r.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')));
    let mut files = walk(dir);
    files.retain(|p| p.is_file() && !hidden(p));
    files.sort_by_cached_key(|p| std::cmp::Reverse(mtime(p)));
    let mut docs = vec![];
    for p in files {
        let name = name_of(&p);
        match doc_text(&p) {
            Err(e) => log(format!("notes: cannot read {name}: {e}")),
            Ok(None) => log(format!("notes: skipping {name} (unsupported type)")),
            Ok(Some(text)) => {
                let text = BLANKS.replace_all(&text, " ");
                let text = GAPS.replace_all(&text, "\n\n");
                let text = head(strip(&text), DOC_CHARS);
                if !text.is_empty() {
                    docs.push(Doc { name, time: file_time(&p), text: text.into() });
                }
            }
        }
    }
    docs
}

/// Made-up mail for `brief refresh --demo`.
pub fn demo_messages(now: &Dt) -> Vec<Obj> {
    let all = [
        ("Work", "Meera <meera@work.example>", "Design review prep", 1, false, "Can you send me the onboarding metrics deck before the 4pm design review today?"),
        ("Gmail", "Rahul (Acme Corp) <rahul@acme.example>", "Contract redlines", 3, false, "Attached are our redlines. Need your sign-off by Wednesday EOD so legal can file."),
        ("Work", "HR <hr@work.example>", "FW: Offsite dates", 5, false, "Offsite is confirmed for Dec 18-19 in Goa. Please book travel by Friday."),
        ("Gmail", "Priya <priya@mail.example>", "Lunch tomorrow?", 6, false, "Are we still on for lunch tomorrow at 1pm at Cafe Mocha?"),
        ("Gmail", "noreply@bank.example", "Your November statement is ready", 8, true, ""),
        ("Gmail", "TechWeekly <newsletter@techweekly.example>", "This week in AI", 10, true, ""),
    ];
    let one = |(source, from, subject, h, bulk, body): (&str, &str, &str, i64, bool, &str)| {
        let mut m = make_msg(source, from, subject, Some(&(now - jiff::SignedDuration::from_hours(h))), bulk, body, "");
        m.insert("seen".into(), json!(iso(now)));
        m
    };
    all.into_iter().map(one).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_dates() {
        let now = from_iso("2026-12-09T12:00:00+05:30").unwrap(); // a Wednesday
        let at = |t: &str| parse_web_date(t, &now).map(|d| fmt(&d, "%Y-%m-%d %H:%M"));
        for (t, want) in [
            ("Tue, Dec 8, 2026, 4:05\u{202f}PM", Some("2026-12-08 16:05")),
            ("Tue 8 Dec 2026 09:10", Some("2026-12-08 09:10")),
            ("2026-12-08 9:10", Some("2026-12-08 09:10")),
            ("08.12.2026 12:30 (IST)", Some("2026-12-08 12:30")),
            ("Dec 8 2026 12:05 am", Some("2026-12-08 00:05")),
            ("Today 18:53", Some("2026-12-09 18:53")),
            ("yesterday 1:05 PM", Some("2026-12-08 13:05")),
            ("Fri 09:10", Some("2026-12-04 09:10")),
            ("31.02.2026 10:00", None),
            ("whenever", None),
        ] {
            assert_eq!(at(t).as_deref(), want, "{t}");
        }
    }

    #[test]
    fn mail_text() {
        let raw = b"From: Ann <ann@x.org>\r\nSubject: Hi\r\nMessage-ID: <1@x>\r\nDate: Tue, 08 Dec 2026 10:00:00 +0530\r\nContent-Type: text/html\r\n\r\n<p>See https://x.org/a?b now</p><br>> old\r\n<div>Bye</div>On Mon, someone wrote:</p>gone";
        let m = parse_imap(raw, "Box");
        assert_eq!((s(&m, "body"), yes(&m, "bulk")), ("See [link] now Bye", false));
        assert!(yes(&parse_imap(b"From: News <no-reply@x.org>\r\n\r\nx", "Box"), "bulk"));
    }
}
