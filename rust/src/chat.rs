//! `brief chat` and `brief ask`.
use crate::agent;
use crate::args::Parsed;
use crate::assistant::{say, Assistant, Mode, MODES};
use crate::backend::Backend;
use crate::cleanup::{self, wake_fd, INT_EXIT, INT_PROMPT, ON_INT};
use crate::common::*;
use crate::fetch::fetch_quietly;
use crate::llm::{self, message, Ask};
use crate::pyjson::py_str;
use crate::pytext::strip;
use crate::stats::{record_run, Live};
use crate::tune::{self, Tune};
use serde_json::{json, Value};
use std::io::IsTerminal;
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub fn load_tune(args: &Parsed, more: &[String]) -> Res<Arc<Tune>> {
    let mut sets = args.all("--set");
    sets.extend_from_slice(more);
    tune::load(args.get("--profile"), &sets).map(Arc::new)
}

fn timing_line(t: &Value) -> Option<String> {
    let n = |k: &str| t.get(k).map_or("0".into(), py_str);
    let f = |k: &str| t[k].as_f64().unwrap_or(0.0);
    (t.as_object()?.len() > 0).then(|| {
        format!(
            "(read {} tok, {} from cache, {:.1} tok/s · wrote {} tok, {:.1} tok/s)",
            n("prompt_n"), n("cache_n"), f("prompt_per_second"), n("predicted_n"), f("predicted_per_second")
        )
    })
}

/// Reads lines from the terminal (or a pipe). Ctrl+C and end of input give None.
struct Lines {
    held: Vec<u8>,
}
impl Lines {
    fn ask(&mut self, prompt: &str) -> Option<String> {
        put(format_args!("{prompt}"), "");
        flush();
        let wake = wake_fd();
        ON_INT.store(INT_PROMPT, Ordering::SeqCst);
        let line = self.line(wake);
        ON_INT.store(INT_EXIT, Ordering::SeqCst);
        line
    }
    fn line(&mut self, wake: i32) -> Option<String> {
        loop {
            if let Some(i) = self.held.iter().position(|b| *b == b'\n') {
                let l: Vec<u8> = self.held.drain(..=i).collect();
                return Some(String::from_utf8_lossy(&l).trim_end_matches(['\n', '\r']).into());
            }
            let mut fds = [libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: wake, events: libc::POLLIN, revents: 0 }];
            let mut buf = [0u8; 4096];
            // SAFETY: valid arrays and lengths; both descriptors stay open.
            let n = unsafe {
                if libc::poll(fds.as_mut_ptr(), 2, -1) < 0 {
                    continue; // a signal
                }
                if fds[1].revents != 0 {
                    libc::read(wake, buf.as_mut_ptr().cast(), 1);
                    return None;
                }
                libc::read(0, buf.as_mut_ptr().cast(), buf.len())
            };
            if n <= 0 {
                let rest = std::mem::take(&mut self.held);
                return (!rest.is_empty()).then(|| String::from_utf8_lossy(&rest).into_owned());
            }
            self.held.extend_from_slice(&buf[..n as usize]);
        }
    }
}

struct Chat {
    cfg: Arc<Obj>,
    live: Arc<Live>,
    backend: Backend,
    assistant: Arc<Assistant>,
    history: Vec<Value>,
    last: Value,
    tty: bool,
}

impl Chat {
    fn dim(&self, t: &str) -> String {
        if self.tty {
            format!("\x1b[2m{t}\x1b[0m")
        } else {
            t.into()
        }
    }

    fn ask(&mut self, q: &str) -> Res<()> {
        let a = self.assistant.clone();
        a.wait_started()?;
        if a.mode() == Mode::Agent {
            return match self.ask_agent(q) {
                Err(Fail::Err(agent::AGENT, e)) => {
                    println!("\n{e}");
                    Ok(())
                }
                r => r,
            };
        }
        let tune = a.tune();
        if !llm::server_up(&tune) {
            say("(starting the model again...)"); // e.g. the nightly refresh stopped the server we were sharing
            self.backend.again(&tune)?;
            a.invalidate();
        }
        let context = a.get()?;
        a.ready();
        self.live.begin("chat", 0);
        put(format_args!("assistant › "), "");
        flush();
        let msgs = a.with_context(&self.history, q, &context);
        let (reply, t) = llm::chat(&tune, "chat", &msgs, &self.live, Ask { echo: true, ..Default::default() })?;
        self.live.end();
        self.last = t;
        if let (true, Some(l)) = (self.tty, timing_line(&self.last)) {
            println!("{}", self.dim(&l));
        }
        self.history.extend([message("user", q), message("assistant", &reply)]);
        Ok(())
    }

    fn ask_agent(&mut self, q: &str) -> Res<()> {
        put(format_args!("phone agent › "), "");
        flush();
        let d = agent::ask(&self.assistant.tune(), q, &self.history)?;
        let steps = agent::steps_text(&d);
        for l in &steps {
            put(format_args!("\n{}", self.dim(&format!("  {l}"))), "");
        }
        let answer = d["answer"].as_str().unwrap_or("");
        println!("{}{}", if steps.is_empty() { "" } else { "\n" }, if answer.is_empty() { "(no answer)" } else { answer });
        if self.tty {
            println!("{}", self.dim(&format!("{} s on the phone", d.get("seconds").map_or("?".into(), py_str))));
        }
        self.history.extend([message("user", q), message("assistant", answer)]);
        Ok(())
    }

    /// One line typed at the prompt. False: leave.
    fn command(&mut self, q: &str, args: &Parsed, sets: &mut Vec<String>) -> Res<bool> {
        let a = self.assistant.clone();
        let fetch = !args.has("--no-fetch");
        let word = q.split_whitespace().next().unwrap_or("");
        match word {
            "/quit" | "/exit" | "/q" if q == word => return Ok(false),
            "/reset" if q == word => {
                self.history.clear();
                println!("(conversation cleared)");
            }
            "/context" => {
                let Some(new) = Mode::find(strip(&q[8..])) else {
                    let all: Vec<String> = MODES.iter().map(|m| format!("{} ({})", m.1, m.2)).collect();
                    println!("context: {}. Switch with /context MODE: {}", a.mode().name(), all.join(", "));
                    return Ok(true);
                };
                a.wait_started()?;
                a.set_mode(new);
                self.history.clear();
                if new == Mode::All && fetch {
                    say("(fetching new mail...)");
                    fetch_quietly(&self.cfg)?;
                }
                a.get_early();
                println!("(context: {}, {}; conversation cleared)", new.name(), new.about());
            }
            "/refresh" if q == word => {
                if a.mode() != Mode::All {
                    println!("(/refresh fetches mail, which context all uses: /context all)");
                    return Ok(true);
                }
                a.wait_started()?;
                fetch_quietly(&self.cfg)?;
                a.get_early();
            }
            _ if q.starts_with("/set") => {
                let kv = strip(&q[4..]);
                if !kv.contains('=') {
                    println!("usage: /set section.key=value   e.g. /set sampling.temperature=0.7  /set server.threads=3");
                    return Ok(true);
                }
                let mut all = sets.clone();
                all.push(kv.into());
                let new = match load_tune(args, &all) {
                    Err(Fail::Exit(e)) => {
                        println!("{e}");
                        return Ok(true);
                    }
                    r => r?,
                };
                *sets = all;
                let restart = new.launch_hash() != a.tune().launch_hash();
                a.set_tune(&new);
                self.live.set_tune(&new);
                if restart {
                    a.wait_started()?;
                    say("(launch setting changed: restarting the model; the context is re-read from its cache)");
                    self.backend.restart(&new)?;
                    a.invalidate();
                    a.get_early();
                } else {
                    say(&format!("(set {kv}; applies from the next question)"));
                }
            }
            "/stats" if q == word => {
                println!("{}", timing_line(&self.last).unwrap_or_else(|| "(no question asked yet)".into()));
                for l in self.live.summary() {
                    println!("{l}");
                }
            }
            "/config" if q == word => println!("{}", a.tune().show()),
            "/status" | "/log" | "/keys" => {
                let n = q.split_whitespace().nth(1).and_then(|n| n.parse().ok()).filter(|n| *n >= 0).unwrap_or(20);
                match agent::info(&a.tune(), &word[1..], n) {
                    Err(Fail::Err(agent::AGENT, e)) => println!("{e}"),
                    r => r?,
                }
            }
            "brief" => println!(
                "(that's a terminal command: /quit first, then run it. Here you can use /status, /log [N], /keys for the phone agent, /context, /reset, /stats, /config.)"
            ),
            _ if q.starts_with('/') => println!("(unknown command {word}: try /context /reset /set /stats /config /status /log /keys /quit)"),
            "" => {}
            _ => self.ask(q)?,
        }
        Ok(true)
    }

    fn intro(&self, tune: &Tune, no_fetch: bool) {
        let mode = self.assistant.mode();
        let what = match mode {
            Mode::Plain => "Chat with the model (no mail or notes).".into(),
            Mode::Notes => "Your assistant, with your notes folder.".into(),
            Mode::All => "Your personal assistant. Ask about your mail, notes and week.".into(),
            Mode::Agent => format!("The phone agent at {}: it can check and do things on the phone (slow: 40 s+).", agent::url(tune)),
        };
        let with = |on: bool, t: &'static str| if on { t } else { "" };
        println!(
            "{what}   context: {} ({})\n  /context plain|notes|all|agent   /reset new conversation   /set key=value   /stats   /config   /quit{}{}{}",
            mode.name(), mode.about(),
            with(mode == Mode::All, "   /refresh fetch new mail"),
            with(mode == Mode::Agent, "\n  /status   /log [N]   /keys   (the phone agent's state, requests and access keys)"),
            with(mode == Mode::All && !no_fetch, "\n(fetching new mail in the background; you can ask already)")
        );
    }
}

pub fn run(args: &Parsed, context: Option<&str>) -> Res<()> {
    let cfg = Arc::new(load_config()?);
    let tune = load_tune(args, &[])?;
    if llm::refresh_running() {
        log("a refresh (`brief refresh` or the nightly job) is using the model right now; answers wait for it to finish (follow it with `brief logs`)");
    }
    let live = Live::new(&tune, Some("off")); // tokens stream to the terminal; totals are kept for /stats and runs.jsonl
    let mut backend = Backend::new(&tune, &live);
    let question = args.pos.join(" ");
    let mode = Mode::check(context.unwrap_or(tune.stage("chat")["context"].as_str().unwrap_or("plain")))?;
    let (t, l) = (tune.clone(), live.clone());
    cleanup::at_end(Box::new(move || {
        let _ = record_run("chat", &t, &l, json!({}));
    }));
    if mode != Mode::Agent {
        backend.start_early()?; // the phone agent needs no model here; one starts if you switch /context
    }
    let no_fetch = args.has("--no-fetch");
    let assistant = Assistant::start(&cfg, &tune, mode, backend.proc.clone(), !no_fetch, question.is_empty());
    let mut chat = Chat { cfg, live, backend, assistant, history: vec![], last: json!({}), tty: std::io::stdout().is_terminal() };
    if !question.is_empty() {
        return chat.ask(&question);
    }
    chat.intro(&tune, no_fetch);
    let (mut lines, mut sets) = (Lines { held: vec![] }, vec![]);
    loop {
        let Some(q) = lines.ask("\nyou › ") else {
            println!();
            return Ok(());
        };
        if !chat.command(strip(&q), args, &mut sets)? {
            return Ok(());
        }
    }
}
