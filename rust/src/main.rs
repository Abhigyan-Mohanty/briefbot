//! briefbot: a private weekly brief built from your mail and notes, by a local LLM (command line only).
//! See README.md in the project folder; `brief` without arguments shows the commands.

/// Like the standard one, except that a closed pipe (`brief status | head`) is not an error.
macro_rules! println {
    () => { $crate::common::put(format_args!(""), "\n") };
    ($($t:tt)*) => { $crate::common::put(format_args!($($t)*), "\n") };
}

mod agent;
mod args;
mod assistant;
mod backend;
mod bench;
mod browser;
mod chat;
mod cleanup;
mod common;
mod evalset;
mod fetch;
mod http;
mod imap;
mod llm;
mod mailin;
mod phone;
mod pipeline;
mod pyjson;
mod pytext;
mod signals;
mod stats;
mod tls;
mod tune;

use args::{choice, int, opt, Cmd, Kind, Opt, Parsed, Pos};
use backend::Backend;
use chat::load_tune;
use common::*;
use pyjson::{dumps_utf8, py_str, str_repr};
use pytext::{head, strip};
use serde_json::{json, Value};
use stats::{record_run, Live};
use std::fs;
use std::io::{BufRead, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

const PROFILE: Opt = opt("--profile", Kind::Value);
const SET: Opt = opt("--set", Kind::Append);
const STATS: Opt = choice("--stats", &["panel", "plain", "off"]);
const CONTEXT: Opt = choice("--context", &["plain", "notes", "all", "agent"]);
const NO_FETCH: Opt = opt("--no-fetch", Kind::Flag);

macro_rules! cmd {
    ($name:literal, $pos:expr, [$($o:expr),*]) => {
        Cmd { name: $name, help: include_str!(concat!("help/", $name, ".txt")), opts: &[$($o),*], pos: $pos, exclusive: &[] }
    };
}
static COMMANDS: [Cmd; 16] = [
    cmd!("refresh", Pos::None, [PROFILE, SET, STATS, opt("--demo", Kind::Flag), opt("--out", Kind::Value)]),
    cmd!("ask", Pos::Any("question"), [PROFILE, SET, NO_FETCH, CONTEXT]),
    cmd!("chat", Pos::Any("question"), [PROFILE, SET, NO_FETCH, CONTEXT]),
    cmd!("agent", Pos::Any("question"), [
        PROFILE, SET, opt("--status", Kind::Flag), int("--log", Kind::Optional("20")), opt("--keys", Kind::Flag), opt("--add-key", Kind::Value),
        opt("--tools", Kind::Value), int("--per-hour", Kind::Value), opt("--remove-key", Kind::Value)
    ]),
    cmd!("digest", Pos::None, [PROFILE, SET, STATS, opt("--rebuild", Kind::Flag), opt("--export", Kind::Value)]),
    cmd!("bench", Pos::None, [PROFILE, SET, opt("--dry-run", Kind::Flag)]),
    cmd!("eval", Pos::Optional("action", &["run", "init"]), [PROFILE, SET, STATS, int("--n", Kind::Value)]),
    cmd!("config", Pos::Optional("action", &["show", "edit", "cmd"]), [PROFILE, SET]),
    cmd!("llm", Pos::Rest("extra"), [PROFILE, SET]), // for start-llm.sh
    cmd!("fetch", Pos::None, []),
    cmd!("login", Pos::One("name"), []),
    cmd!("status", Pos::None, [PROFILE, SET]),
    cmd!("open", Pos::None, []),
    cmd!("enable", Pos::None, []),
    cmd!("disable", Pos::None, []),
    cmd!("logs", Pos::None, []),
];

// ---------------------------------------------------------------- refresh

/// Puts the note in place in one step: it is never half-written.
fn write_note(path: &Path, text: &str) -> Res<()> {
    hold_if_quitting();
    let dir = path.parent().unwrap();
    at(dir, fs::create_dir_all(dir))?;
    let tmp = path.with_file_name(format!(".{}.tmp", name_of(path)));
    at(&tmp, fs::write(&tmp, text))?;
    at(path, fs::rename(&tmp, path))
}

fn refresh(args: &Parsed) -> Res<()> {
    at(&CACHE_DIR, fs::create_dir_all(&*CACHE_DIR))?;
    let lockf = CACHE_DIR.join("lock");
    let held = at(&lockf, fs::File::create(&lockf))?;
    if !flock(&held, false) {
        return quit("A refresh is already running."); // nightly job vs. manual run
    }
    let tune = load_tune(args, &[])?;
    let (t0, now, cfg) = (Instant::now(), now_local(), load_config()?);
    let (mon, sun) = week_of(&now);
    let since = window_start(&now);
    let dir = args.get("--out").map(PathBuf::from).unwrap_or_else(|| notes_dir(&cfg));
    let docs = fetch::read_docs(&docs_dir(&cfg));
    let demo = args.has("--demo");
    let (msgs, errors) = if demo {
        (fetch::demo_messages(&now), vec![])
    } else if !yes(&cfg, "source") && docs.is_empty() {
        return quit(format!("Nothing to brief: no mail sources in {} and no documents in the notes folder.", CONFIG.display()));
    } else {
        fetch::fetch_all(&cfg, &since, &now)?
    };
    let bulk = msgs.iter().filter(|m| yes(m, "bulk")).count();
    log(format!("{} emails ({bulk} newsletters) since {}, {} notes", msgs.len(), since.strftime("%a %d %b"), docs.len()));

    let live = Live::new(&tune, args.get("--stats"));
    let mut backend = Backend::new(&tune, &live);
    let mut stats = None;
    let brief = if msgs.is_empty() && docs.is_empty() {
        "_No mail or notes yet this week._".to_string()
    } else {
        match pipeline::build_brief(&tune, &msgs, &docs, &now, &cfg, &mut backend, &live, !demo) {
            Ok((b, s)) => {
                stats = Some(s);
                b
            }
            Err(Fail::Exit(e)) => return quit(e),
            Err(e) => {
                // keep the previous note rather than replacing it with nothing
                live.close();
                notify(&format!("Weekly note refresh failed: {e}"));
                record_run("refresh", &tune, &live, json!({"error": e.to_string()}))?;
                return quit(format!("LLM step failed, note left unchanged: {e}"));
            }
        }
    };
    live.close();

    let secs = t0.elapsed().as_secs();
    let mut meta = format!(
        "Refreshed {} · {} emails ({bulk} newsletters) · {} notes · took {}m {}s",
        now.strftime("%a %d %b %H:%M"), msgs.len(), docs.len(), secs / 60, secs % 60
    );
    let mut extra = json!({"emails": msgs.len(), "notes": docs.len()});
    if let Some(s) = &stats {
        meta += &format!(" · digested {} new, {} cached · {}", s.digested, s.cached, tune.model_name());
        if s.failed > 0 {
            meta += &format!(" · {} digests failed", s.failed);
        }
        if s.flagged > 0 {
            meta += &format!(" · {} items flagged ⚠", s.flagged);
        }
        let e = extra.as_object_mut().unwrap();
        e.extend(s.json());
        e.insert("items".into(), json!(s.items));
        e.insert("flagged".into(), json!(s.flagged));
    }
    let mut warn: String = errors.iter().map(|e| format!("> ⚠ {e}\n")).collect();
    if !warn.is_empty() {
        warn.push('\n');
    }
    let w = now.date().iso_week_date();
    let text = format!(
        "# Headlines: Week {}, {}{}\n_{} - {}_  \n_{meta}_\n\n{warn}{brief}\n",
        w.week(), w.year(), if demo { " (demo)" } else { "" }, mon.strftime("%a %d %b"), sun.strftime("%a %d %b %Y")
    );
    let path = note_path(&dir, &now);
    write_note(&path, &text)?;
    if !errors.is_empty() {
        notify(&errors.join("; "));
    }
    println!("{brief}");
    log(format!("wrote {}", path.display()));
    for l in live.summary() {
        log(l);
    }
    record_run("refresh", &tune, &live, extra)?;
    if backend.proc.is_some() && !demo {
        // the model is loaded anyway: make tomorrow's first question instant
        let warm = assistant::assistant_context(&cfg, &now_local(), &tune).and_then(|c| assistant::warm_cache(&tune, &c.0, &Default::default()));
        if let Err(e) = warm {
            log(format!("assistant cache not prepared: {e}"));
        }
    }
    Ok(())
}

fn digest(args: &Parsed) -> Res<()> {
    let tune = load_tune(args, &[])?;
    if let Some(p) = args.get("--export").filter(|p| !p.is_empty()) {
        return export_dataset(Path::new(p));
    }
    let (now, cfg) = (now_local(), load_config()?);
    let msgs = fetch::recent(&fetch::load_cache()?, &window_start(&now));
    let docs = fetch::read_docs(&docs_dir(&cfg));
    let mut jobs = pipeline::jobs_for(&msgs, &docs);
    let live = Live::new(&tune, args.get("--stats"));
    let before = pipeline::load_digests();
    let rebuild = args.has("--rebuild");
    let mut backend = Backend::new(&tune, &live);
    let done = pipeline::run_map(&tune, &mut jobs, &mut backend, &live, rebuild, true);
    backend.close();
    live.close();
    let (digests, stats) = done?;
    for j in &jobs {
        let e = digests.get(&j.key);
        let state = match e {
            Some(e) if e.get("error").is_some() => "error",
            _ if before.contains_key(&j.key) && !rebuild => "cached",
            _ => "new",
        };
        let items = pipeline::items_of(e);
        println!("{state:<7} {:<22} {:<40} {} items", head(&j.src, 22), j.label, items.len());
        for it in items {
            println!("          {}", pipeline::item_line(it, &j.src));
        }
    }
    println!("\n{} digests: {} cached, {} new, {} failed", stats.jobs, stats.cached, stats.digested, stats.failed);
    for l in live.summary() {
        println!("{l}");
    }
    record_run("digest", &tune, &live, Value::Object(stats.json()))
}

/// The digest cache as chat-format JSONL: a training set for a future LoRA fine-tune of the map stage.
/// It contains your mail: keep it on this laptop.
fn export_dataset(path: &Path) -> Res<()> {
    let tune = tune::load(None, &[])?;
    let prompts = [tune.text("map", "prompt")?, tune.text("map", "note_prompt")?];
    let (mut out, mut n) = (String::new(), 0);
    for e in pipeline::load_digests().values() {
        if e.get("in").is_none() || e.get("error").is_some_and(pyjson::truthy) {
            continue;
        }
        let answer = dumps_utf8(&json!({"items": e["items"]}));
        let msgs = json!([llm::message("system", &prompts[(e["kind"] == "note") as usize]), llm::message("user", &py_str(&e["in"])), llm::message("assistant", &answer)]);
        out += &dumps_utf8(&json!({"messages": msgs, "model": e["model"]}));
        out.push('\n');
        n += 1;
    }
    at(path, fs::write(path, ""))?;
    only_mine(path)?;
    at(path, fs::write(path, out))?;
    println!("Wrote {n} examples to {} (private: it contains your mail). Correct wrong ones before training.", path.display());
    Ok(())
}

// ---------------------------------------------------------------- assistant and tuning

fn agent_cmd(args: &Parsed) -> Res<()> {
    let tune = load_tune(args, &[])?;
    let done = if args.has("--status") {
        agent::info(&tune, "status", 0)
    } else if let Some(n) = args.get("--log") {
        agent::info(&tune, "log", n.trim().parse().unwrap_or(20))
    } else if args.has("--keys") {
        agent::info(&tune, "keys", 0)
    } else if let Some(name) = args.get("--add-key").filter(|n| !n.is_empty()) {
        let mut a = vec!["add-key", name, "--tools", args.get("--tools").unwrap_or("guest")];
        if let Some(n) = args.get("--per-hour") {
            a.extend(["--per-hour", n]);
        }
        agent::remote(&tune, &a).map(|k| {
            println!(
                "Key for {name} (shown once; send it privately):\n{k}\nThey use it at {} (browser), or with device-bench/termux/agent/phone-agent.py.",
                agent::url(&tune)
            )
        })
    } else if let Some(name) = args.get("--remove-key").filter(|n| !n.is_empty()) {
        agent::remote(&tune, &["remove-key", name]).map(|t| println!("{t}"))
    } else {
        chat::run(args, Some("agent"))
    };
    match done {
        Err(Fail::Err(agent::AGENT, e)) => quit(e),
        r => r,
    }
}

fn config(args: &Parsed) -> Res<()> {
    let tune = load_tune(args, &[])?;
    match args.pos.first().map(|a| a.as_str()) {
        Some("edit") => {
            let editor = std::env::var("EDITOR").unwrap_or_else(|_| "nano".into());
            at(Path::new(&editor), Command::new(&editor).arg(&*TUNE).status())?;
        }
        Some("cmd") => println!("{}", tune.server_argv().iter().map(|a| sh_quote(a)).collect::<Vec<_>>().join(" ")),
        _ => println!("{}", tune.show()),
    }
    Ok(())
}

fn eval(args: &Parsed) -> Res<()> {
    if args.pos.first().is_some_and(|a| a == "init") {
        return evalset::init(args.get("--n").and_then(|n| n.trim().parse().ok()).unwrap_or(40));
    }
    let tune = load_tune(args, &[])?;
    let live = Live::new(&tune, args.get("--stats"));
    let mut backend = Backend::new(&tune, &live);
    let done = evalset::eval(&tune, &mut backend, &live);
    backend.close();
    live.close();
    record_run("eval", &tune, &live, json!({"eval": done?}))
}

/// Run llama-server in the foreground with the resolved settings (start-llm.sh calls this).
fn llm_cmd(args: &Parsed) -> Res<()> {
    let mut argv = load_tune(args, &[])?.server_argv();
    argv.extend(args.pos.iter().cloned());
    let e = Command::new(&argv[0]).args(&argv[1..]).env("LD_LIBRARY_PATH", llm::library_path(&argv[0])).exec();
    at(Path::new(&argv[0]), Err(e))
}

// ---------------------------------------------------------------- mail and housekeeping

fn fetch_cmd() -> Res<()> {
    let (now, cfg) = (now_local(), load_config()?);
    let since = window_start(&now);
    let (msgs, errors) = fetch::fetch_all(&cfg, &since, &now)?;
    for m in &msgs {
        println!(
            "{}  {:<10} {}{:<40}  {}",
            msg_time(m).strftime("%a %d %b %H:%M"), s(m, "source"), if yes(m, "bulk") { "[bulk] " } else { "" }, head(s(m, "from"), 40), head(s(m, "subject"), 70)
        );
    }
    let bad = if errors.is_empty() { String::new() } else { format!(", {} source errors", errors.len()) };
    println!("\n{} messages since {}{bad}", msgs.len(), since.strftime("%a %d %b"));
    Ok(())
}

fn read_line() -> String {
    let mut l = String::new();
    let _ = std::io::stdin().lock().read_line(&mut l);
    l.trim_end_matches(['\r', '\n']).into()
}

fn login(args: &Parsed) -> Res<()> {
    let cfg = load_config()?;
    let want = &args.pos[0];
    let Some(src) = sources(&cfg).into_iter().find(|x| s(x, "name").to_lowercase() == want.to_lowercase()) else {
        return quit(format!("No source named {} in {}", str_repr(want), CONFIG.display()));
    };
    let (name, kind) = (source_name(src), text_or(src, "type", "imap"));
    if kind != "webmail" && kind != "imap" {
        return browser_login(&name);
    }
    let default = fetch::credentials(src)?.0;
    put(format_args!("{name} username{}: ", if default.is_empty() { String::new() } else { format!(" [{default}]") }), "");
    flush();
    let typed = read_line();
    let user = if strip(&typed).is_empty() { default } else { strip(&typed).into() };
    let ask = format!("{name} password (saved in your GNOME keyring, not in a file): ");
    let pw = rpassword::prompt_password(&ask).unwrap_or_else(|_| {
        let _ = write!(std::io::stderr(), "{ask}"); // no terminal
        read_line()
    });
    if user.is_empty() || pw.is_empty() {
        return quit("Username and password are both needed.");
    }
    fetch::remember(&name, &user, &pw)?;
    println!("Saved. Testing {name}...");
    let now = now_local();
    let msgs = match fetch::fetch_one(src, &window_start(&now), &now) {
        Ok(m) => m,
        Err(e) => return quit(format!("Test failed: {e}")),
    };
    let n = msgs.len();
    let mut cache = fetch::load_cache()?;
    fetch::add_to_cache(&mut cache, msgs, &now);
    let mut errors = fetch::last_errors();
    errors.retain(|e| !e.starts_with(&format!("{name}:")));
    fetch::store(cache, &errors, &now)?;
    println!("Works: {n} messages from {name}. `brief chat` will include them.");
    Ok(())
}

fn browser_login(name: &str) -> Res<()> {
    let exe = browser::chromium()?;
    fetch::make_profiles()?;
    println!("Sign in to {name} in the browser window that opens, wait for your inbox, then close the window.");
    flush();
    // A plain browser (not automation-controlled), so Google's sign-in accepts it.
    // --password-store=basic matches what the headless scraper uses, so the saved session is readable.
    let mut c = Command::new(&exe);
    c.arg(format!("--user-data-dir={}", PROFILES.join(name).display()));
    c.args(["--password-store=basic", "--no-first-run", "--no-default-browser-check", "https://mail.google.com/mail/u/0/"]);
    at(&exe, c.stderr(Stdio::null()).status())?;
    println!("Saved. Test it with: brief fetch");
    Ok(())
}

fn status(args: &Parsed) -> Res<()> {
    let (now, cfg) = (now_local(), load_config()?);
    let tune = load_tune(args, &[])?;
    // both can take seconds when the phone is away: ask at the same time
    let (t1, t2) = (tune.clone(), tune.clone());
    let agent_up = std::thread::spawn(move || agent::up(&t1));
    let llm_up = std::thread::spawn(move || llm::server_up(&t2));
    let path = note_path(&notes_dir(&cfg), &now);
    println!("This week's note: {}", path.display());
    println!("  {}", if path.exists() { format!("last refreshed {}", file_time(&path).strftime("%a %d %b %H:%M")) } else { "not created yet (run: brief refresh)".into() });
    let dir = docs_dir(&cfg);
    println!("Notes folder:     {} ({} files)", dir.display(), walk(&dir).iter().filter(|p| p.is_file()).count());
    println!("Mail sources:");
    let errors = fetch::last_errors();
    for x in sources(&cfg) {
        let (name, kind) = (source_name(x), text_or(x, "type", "imap"));
        let mut state = if kind == "imap" || kind == "webmail" {
            let (user, pw) = fetch::credentials(x)?;
            if user.is_empty() || pw.is_empty() { format!("needs credentials (run: brief login {name})") } else { "username + password saved".into() }
        } else if PROFILES.join(&name).exists() {
            "signed in".into()
        } else {
            format!("not signed in (run: brief login {name})")
        };
        if let Some(e) = errors.iter().find_map(|e| e.strip_prefix(&format!("{name}:"))) {
            state += &format!("; last fetch failed: {}", e.trim());
        }
        println!("  {name:<12} {kind:<10} {state}");
    }
    println!("Mail cache:       {} messages (last {KEEP_DAYS} days)", fetch::load_cache()?.len());
    println!("Digest cache:     {} digested emails/notes", pipeline::load_digests().keys().filter(|k| !k.starts_with("reduce:")).count());
    let agent_up = agent_up.join().unwrap_or(false);
    println!("Phone agent:      {} ({}; brief agent)", agent::url(&tune), if agent_up { "up" } else { "not reachable" });
    let model = match (llm_up.join().unwrap_or(false), tune.is_remote()) {
        (true, _) => "running",
        (_, true) => "not reachable",
        _ => "stopped, starts automatically",
    };
    let where_ = if tune.is_remote() { format!(" at {}", tune.url()) } else { String::new() };
    println!("LLM:              {} (profile {}; {model}{where_}); settings: brief config show", tune.model_name(), if tune.profile.is_empty() { "-" } else { &tune.profile });
    if let Some(r) = fs::read_to_string(&*RUNS).ok().and_then(|t| pyjson::loads(t.lines().last()?).ok()) {
        println!("Last run:         {} {} · {}s · {}", py_str(&r["cmd"]), head(&py_str(&r["ts"]), 16), py_str(&r["total_s"]), py_str(&r["model"]));
    }
    let timer = format!("{UNIT}.timer");
    let ask = |a: &[&str]| run(&[&["systemctl", "--user"], a].concat(), 20).map(|d| strip(&d.out).to_string());
    let enabled = ask(&["is-enabled", &timer])?;
    println!("Nightly refresh:  {}", if enabled.is_empty() || enabled == "not-found" { "not installed (run: brief enable)" } else { &enabled });
    if enabled == "enabled" {
        println!("  next run: {}", ask(&["show", &timer, "-p", "NextElapseUSecRealtime", "--value"])?);
    }
    Ok(())
}

fn open_note() -> Res<()> {
    let path = note_path(&notes_dir(&load_config()?), &now_local());
    if !path.exists() {
        return quit(format!("{} doesn't exist yet. Run: brief refresh", path.display()));
    }
    at(Path::new("xdg-open"), Command::new("xdg-open").arg(&path).stdout(Stdio::null()).stderr(Stdio::null()).spawn()).map(drop)
}

fn systemctl(a: &[&str]) -> Res<()> {
    let st = at(Path::new("systemctl"), Command::new("systemctl").arg("--user").args(a).status())?;
    if !st.success() {
        return quit(format!("systemctl --user {} failed (exit status {})", a.join(" "), st.code().unwrap_or(-1)));
    }
    Ok(())
}

fn enable() -> Res<()> {
    let units = home().join(".config/systemd/user");
    at(&units, fs::create_dir_all(&units))?;
    let service = format!(
        "[Unit]\nDescription=briefbot: refresh this week's note in ~/Desktop/Headlines\n\n\
         [Service]\nType=oneshot\nExecStart={}/brief refresh\nNice=10\nTimeoutStartSec=1h\n",
        ROOT.display()
    );
    let timer = "[Unit]\nDescription=Refresh the weekly briefing note every night at 00:00\n\n\
                 [Timer]\nOnCalendar=*-*-* 00:00:00\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n";
    for (kind, text) in [("service", service.as_str()), ("timer", timer)] {
        let p = units.join(format!("{UNIT}.{kind}"));
        at(&p, fs::write(&p, text))?;
    }
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", &format!("{UNIT}.timer")])?;
    println!("Nightly refresh enabled (00:00; if the laptop was off or asleep then, it runs at next wake-up).");
    Ok(())
}

// ---------------------------------------------------------------- main

fn command(name: &str, args: &Parsed) -> Res<()> {
    match name {
        "refresh" => refresh(args),
        "ask" if args.pos.is_empty() => quit("usage: brief ask \"your question\""),
        "ask" | "chat" => chat::run(args, args.get("--context")),
        "agent" => agent_cmd(args),
        "digest" => digest(args),
        "bench" => bench::bench(&*load_tune(args, &[])?, args.has("--dry-run")),
        "eval" => eval(args),
        "config" => config(args),
        "llm" => llm_cmd(args),
        "fetch" => fetch_cmd(),
        "login" => login(args),
        "status" => status(args),
        "open" => open_note(),
        "enable" => enable(),
        "disable" => {
            let _ = systemctl(&["disable", "--now", &format!("{UNIT}.timer")]);
            println!("Nightly refresh disabled. Re-enable with: brief enable");
            Ok(())
        }
        _ => at(Path::new("journalctl"), Command::new("journalctl").args(["--user", "-u", &format!("{UNIT}.service"), "-n", "60", "--no-pager"]).status()).map(drop),
    }
}

fn main() {
    let argv: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let help = include_str!("help/main.txt");
    let (cmd, args) = match args::dispatch("brief", help, "COMMAND", &COMMANDS, &argv) {
        Ok(Some(x)) => x,
        Ok(None) => return put(format_args!("{help}"), ""),
        Err((text, 0)) => return put(format_args!("{text}"), ""),
        Err((text, code)) => {
            eprint_line(&text);
            std::process::exit(code)
        }
    };
    cleanup::watch_signals();
    let done = command(cmd.name, &args);
    hold_if_quitting();
    if let Err(e) = &done {
        set_log_hook(None);
        flush();
        eprint_line(&match e {
            Fail::Login(t) if t.is_empty() => "not signed in".into(),
            e => e.to_string(),
        });
    }
    cleanup::exit(done.is_err() as i32)
}
