//! The LLM layer: llama-server on 127.0.0.1 (started from tune.toml, restarted when launch flags change)
//! and a small streaming client that reports prompt progress and timings to the live stats panel.
//! With [server] backend = "remote" the server runs elsewhere (the phone over Wi-Fi): brief only checks that it
//! answers and serves the expected model, and sends the API key with every request.
use crate::cleanup::{self, ANSWER, INT_ANSWER, INT_EXIT, MODEL, ON_INT};
use crate::common::*;
use crate::http::{self, Answer, NO_CONNECTION};
use crate::phone;
use crate::pyjson::{dumps, loads};
use crate::pytext::{head, strip};
use crate::stats::Live;
use crate::tune::Tune;
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::{Shutdown, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

static STATE: LazyLock<PathBuf> = LazyLock::new(|| CACHE_DIR.join("llm-server.json")); // pid + launch hash of the server we started
const SECOND: Duration = Duration::from_secs(1);

/// Cuts a request short from another thread. Closing the connection makes llama-server drop the request, so
/// the model is free for the next one at once.
#[derive(Default)]
pub struct Cancel {
    set: AtomicBool,
    sock: Mutex<Option<TcpStream>>,
}
impl Cancel {
    pub fn is_set(&self) -> bool {
        self.set.load(Ordering::SeqCst)
    }
    pub fn set(&self) {
        self.set.store(true, Ordering::SeqCst);
        if let Some(s) = &*lock(&self.sock) {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
    /// Close this connection when cancelled (at once if that already happened).
    pub fn guard(&self, s: TcpStream) {
        let mut held = lock(&self.sock);
        if self.is_set() {
            let _ = s.shutdown(Shutdown::Both);
        }
        *held = Some(s);
    }
    /// Sleeps; true if cancelled meanwhile.
    pub fn wait(&self, d: Duration) -> bool {
        let end = Instant::now() + d;
        while !self.is_set() && Instant::now() < end {
            sleep(Duration::from_millis(50));
        }
        self.is_set()
    }
}

/// A key from this environment variable, else the output of `cmd` (asked once per run).
pub fn key_from(var: &str, cmd: &str, what: &str) -> Res<String> {
    static KEYS: Mutex<Vec<(String, String)>> = Mutex::new(vec![]);
    if let Some(k) = std::env::var(var).ok().filter(|k| !k.is_empty()) {
        return Ok(k);
    }
    if cmd.is_empty() {
        return Ok(String::new());
    }
    let mut keys = lock(&KEYS);
    if let Some(k) = keys.iter().find(|k| k.0 == cmd) {
        return Ok(k.1.clone());
    }
    let r = match shell(cmd, 30) {
        Err(Fail::Err("TimeoutExpired", _)) => return fail(format!("{what} timed out: {cmd}")),
        r => r?,
    };
    let key = strip(&r.out).to_string();
    if !r.ok || key.is_empty() {
        return fail(format!("{what} failed ({cmd}): {}", if r.why().is_empty() { "no output" } else { r.why() }));
    }
    keys.push((cmd.into(), key.clone()));
    Ok(key)
}

fn headers(tune: &Tune) -> Res<Vec<(&'static str, String)>> {
    let mut h = vec![("Content-Type", "application/json".to_string())];
    if tune.is_remote() {
        let key = key_from("BRIEF_LLM_API_KEY", &tune.s("remote", "api_key_cmd"), "[remote] api_key_cmd")?;
        if !key.is_empty() {
            h.push(("Authorization", format!("Bearer {key}")));
        }
    }
    Ok(h)
}

/// The remote server must answer and serve the model tune.toml names (else caches and prompts tuned for one
/// model would be used with another).
fn check_remote(tune: &Tune) -> Res<()> {
    let url = tune.url();
    if !server_up(tune) {
        return fail(format!(
            "the LLM at {url} is not reachable. Is the phone on the same Wi-Fi with its server running? Restart it: \
             ssh phone bin/llm-stop; ssh phone sh .termux/boot/10-llm"
        ));
    }
    let r = http::request(&format!("{url}/props"), None, &headers(tune)?, 10, None)?;
    match r.status {
        200 => {}
        401 => return fail(format!("the LLM at {url} refused the API key ([remote] api_key_cmd)")),
        s => return fail(format!("HTTP Error {s}: {}", r.reason)),
    }
    let props = loads(&r.text()?)?;
    let have = props["model_path"].as_str().unwrap_or("").rsplit('/').next().unwrap_or("").to_string();
    if !have.is_empty() && have != tune.model_name() {
        return fail(format!(
            "the LLM at {url} serves {have}, but tune.toml expects {}: change model.path, or MODEL=... ~/bin/start-llm on the phone",
            tune.model_name()
        ));
    }
    if let Some(n) = props["default_generation_settings"]["n_ctx"].as_i64().filter(|n| *n > 0 && *n < tune.i("server", "ctx")) {
        log(format!("note: the remote server has a {n}-token context, tune.toml asks for {}", tune.s("server", "ctx")));
    }
    Ok(())
}

pub fn server_up(tune: &Tune) -> bool {
    http::request(&(tune.url() + "/health"), None, &[], 2, None).is_ok_and(|r| r.status == 200)
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    pid > 0 && unsafe { libc::kill(pid, 0) } == 0
}
fn terminate(pid: i32) {
    // SAFETY: plain signals to the process (group) that brief recorded as its own server.
    unsafe {
        if libc::killpg(pid, libc::SIGTERM) != 0 {
            libc::kill(pid, libc::SIGTERM);
        }
    }
}

/// Stop a llama-server started by an earlier brief process (e.g. launched with other flags).
fn stop_recorded(st: &Value) {
    if st["backend"] == "phone" {
        phone::kill_remote(st["serial"].as_str().unwrap_or(""));
    }
    let pid = st["pid"].as_i64().unwrap_or(0) as i32;
    if alive(pid) {
        terminate(pid);
        for _ in 0..300 {
            if !alive(pid) {
                break;
            }
            sleep(Duration::from_millis(100));
        }
    }
}

/// The model we started ourselves.
pub struct Proc {
    child: Mutex<Child>,
    tune: Arc<Tune>,
}

/// Start llama-server unless one with the same launch flags is running. Returns the process we started, if any
/// (it is stopped by cleanup::stop_model). With wait=false it returns at once (loading takes a while): call
/// wait_for_server before use.
pub fn start_server(tune: &Arc<Tune>, wait: bool) -> Res<Option<Arc<Proc>>> {
    if tune.is_remote() {
        check_remote(tune)?; // brief neither starts nor stops a remote server
        return Ok(None);
    }
    let want = tune.launch_hash();
    if server_up(tune) {
        let st = read_json(&STATE).unwrap_or(json!({}));
        let other = st["hash"].as_str().is_some_and(|h| h != want);
        if !other || !alive(st["pid"].as_i64().unwrap_or(0) as i32) {
            if other {
                log("a llama-server with other settings is running (not started by brief); using it as is");
            }
            return Ok(None);
        }
        log("launch settings changed; restarting the model");
        stop_recorded(&st);
    }
    at(&LOGS, fs::create_dir_all(&*LOGS))?;
    at(&SLOTS, fs::create_dir_all(&*SLOTS))?; // llama-server refuses to start without it (a fresh install has none)
    let logf = LOGS.join("llm-server.log");
    let out = at(&logf, fs::File::create(&logf))?;
    let argv = tune.server_argv();
    if tune.is_phone() {
        phone::prepare(tune)?; // copies binary/model if needed, forwards the port over USB
    }
    let mut c = Command::new(&argv[0]);
    c.args(&argv[1..]).env("LD_LIBRARY_PATH", library_path(&argv[0])).stdin(Stdio::null()).stdout(out.try_clone()?).stderr(out);
    // Own session: Ctrl+C (stopping an answer in `brief chat`) must not also kill the model, which would
    // make the next question wait for a reload. We stop it ourselves on exit.
    // SAFETY: setsid is safe to call between fork and exec.
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let child = at(argv[0].as_ref(), c.spawn())?;
    let pid = child.id();
    let proc = Arc::new(Proc { child: Mutex::new(child), tune: tune.clone() });
    *lock(&MODEL) = Some(proc.clone());
    let serial = if tune.is_phone() { tune.s("phone", "serial") } else { String::new() };
    let st = json!({"pid": pid, "hash": want, "argv": argv, "backend": tune.backend(), "serial": serial});
    at(&STATE, fs::write(&*STATE, dumps(&st)))?;
    if wait {
        wait_for_server(Some(&proc))?;
    }
    Ok(Some(proc))
}

/// LD_LIBRARY_PATH for a llama.cpp program: its own folder first.
pub fn library_path(exe: &str) -> String {
    let dir = exe.rsplit_once('/').map_or("", |x| x.0);
    format!("{dir}:{}", std::env::var("LD_LIBRARY_PATH").unwrap_or_default())
}

pub fn wait_for_server(proc: Option<&Arc<Proc>>) -> Res<()> {
    let Some(p) = proc else { return Ok(()) };
    let end = Instant::now() + SECOND * p.tune.i("server", "start_timeout").max(0) as u32;
    while Instant::now() < end {
        if server_up(&p.tune) {
            return Ok(());
        }
        if !matches!(lock(&p.child).try_wait(), Ok(None)) {
            break;
        }
        sleep(Duration::from_millis(100));
    }
    hold_if_quitting();
    cleanup::stop_model();
    fail(format!("LLM server failed to start; see {}", LOGS.join("llm-server.log").display()))
}

pub fn stop_server(p: &Proc) {
    let mut c = lock(&p.child);
    if matches!(c.try_wait(), Ok(None)) {
        // SAFETY: the child has not been waited for, so the pid is still ours.
        unsafe { libc::kill(c.id() as i32, libc::SIGTERM) };
        let end = Instant::now() + SECOND * 30;
        while matches!(c.try_wait(), Ok(None)) {
            if Instant::now() > end {
                let _ = c.kill();
                let _ = c.wait();
                break;
            }
            sleep(Duration::from_millis(20));
        }
    }
    if p.tune.is_phone() {
        phone::kill_remote(&p.tune.s("phone", "serial"));
    }
}

/// True while `brief refresh` (e.g. the nightly job) holds the model: answers queue behind it.
pub fn refresh_running() -> bool {
    fs::OpenOptions::new().append(true).create(true).open(CACHE_DIR.join("lock")).is_ok_and(|f| !flock(&f, true))
}

/// POST to llama-server, waiting out 503s (model still loading, or a server shutting down).
fn open(tune: &Tune, path: &str, payload: &Value, cancel: Option<&Cancel>) -> Res<Answer> {
    let (url, body, head_lines) = (tune.url() + path, dumps(payload), headers(tune)?);
    for attempt in 0.. {
        let r = http::request(&url, Some(&body), &head_lines, 3600, cancel);
        let last = attempt >= 89;
        match r {
            Ok(r) if r.status == 200 => return Ok(r),
            Ok(r) if r.status != 503 || last => {
                // llama-server explains a rejected request in the body: show that, not just "400"
                let (status, reason) = (r.status, r.reason.clone());
                let detail = loads(&r.text().unwrap_or_default()).ok().and_then(|v| v["error"]["message"].as_str().map(String::from)).filter(|d| !d.is_empty());
                return fail(detail.map_or_else(|| format!("HTTP Error {status}: {reason}"), |d| format!("llama-server {status} on {path}: {d}")));
            }
            Err(Fail::Err(NO_CONNECTION, t)) if last => return Err(Fail::Err(NO_CONNECTION, t)),
            Ok(_) | Err(Fail::Err(NO_CONNECTION, _)) => {}
            Err(e) => return Err(e),
        }
        if cancel.map_or_else(
            || {
                sleep(SECOND);
                false
            },
            |c| c.wait(SECOND),
        ) {
            return Err(Fail::Cancelled);
        }
    }
    unreachable!()
}

pub fn post(tune: &Tune, path: &str, payload: &Value, cancel: Option<&Cancel>) -> Res<Value> {
    let text = open(tune, path, payload, cancel).and_then(Answer::text);
    if cancel.is_some_and(Cancel::is_set) {
        return Err(Fail::Cancelled);
    }
    Ok(loads(&text?)?)
}

pub fn message(role: &str, content: &str) -> Value {
    json!({"role": role, "content": content})
}

/// How a request's output is constrained and shown.
#[derive(Default)]
pub struct Ask<'a> {
    /// A JSON schema the output must follow (llama.cpp turns it into a grammar), so small models can't
    /// produce malformed output.
    pub schema: Option<&'a Value>,
    /// GBNF text, used instead of the schema.
    pub grammar: Option<&'a str>,
    /// Print tokens as they arrive (chat); Ctrl+C then stops only the answer.
    pub echo: bool,
    pub max_tokens: Option<&'a Value>,
}

/// One streamed chat request with the stage's sampling. Returns (text, timings).
pub fn chat(tune: &Tune, stage: &str, messages: &[Value], live: &Live, ask: Ask) -> Res<(String, Value)> {
    let max = ask.max_tokens.or(tune.stage(stage).get("max_tokens")).cloned().unwrap_or(json!(512));
    let mut payload = json!({"model": tune.get("model", "alias"), "messages": messages, "stream": true, "return_progress": true, "timings_per_token": true, "max_tokens": max});
    let p = payload.as_object_mut().unwrap();
    p.extend(tune.sampling(stage));
    if let Some(g) = ask.grammar {
        p.insert("grammar".into(), json!(g)); // wins over the schema (compact output: no whitespace tokens)
    } else if let Some(s) = ask.schema {
        p.insert("response_format".into(), json!({"type": "json_schema", "json_schema": {"name": stage, "schema": s}}));
    }
    let cancel = ask.echo.then(|| Arc::new(Cancel::default()));
    if let Some(c) = &cancel {
        *lock(&ANSWER) = Some(c.clone());
        ON_INT.store(INT_ANSWER, Ordering::SeqCst);
    }
    let (mut out, mut timings) = (String::new(), json!({}));
    let done = stream(tune, &payload, cancel.as_deref(), |mut ev| {
        if let Some(p) = ev.get("prompt_progress") {
            return live.progress(p);
        }
        if ev["timings"].is_object() {
            timings = ev["timings"].take();
        }
        for ch in ev["choices"].as_array().into_iter().flatten() {
            let delta = ch["delta"]["content"].as_str().unwrap_or("");
            if !delta.is_empty() {
                out.push_str(delta);
                if ask.echo {
                    put(format_args!("{delta}"), "");
                    flush();
                }
                live.token(&timings);
            }
        }
    });
    if ask.echo {
        ON_INT.store(INT_EXIT, Ordering::SeqCst);
        *lock(&ANSWER) = None;
    }
    match done {
        Err(Fail::Cancelled) => put(format_args!(" [stopped]"), ""),
        r => r?,
    }
    if ask.echo {
        println!();
    }
    if timings.as_object().is_some_and(|t| !t.is_empty()) {
        live.done(&timings);
    }
    Ok((out, timings))
}

fn stream(tune: &Tune, payload: &Value, cancel: Option<&Cancel>, mut each: impl FnMut(Value)) -> Res<()> {
    let stopped = || cancel.is_some_and(Cancel::is_set);
    let mut r = BufReader::new(open(tune, "/v1/chat/completions", payload, cancel)?);
    let mut raw = vec![];
    loop {
        raw.clear();
        let got = r.read_until(b'\n', &mut raw);
        if stopped() {
            return Err(Fail::Cancelled);
        }
        if got.inspect_err(|_| hold_if_quitting())? == 0 {
            return Ok(());
        }
        let line = String::from_utf8_lossy(&raw);
        if let Some(ev) = strip(&line).strip_prefix("data:").filter(|l| !l.ends_with("[DONE]")) {
            each(loads(ev)?);
        }
    }
}

/// The chat-template text that every request with this system prompt starts with (system turn plus the
/// user-turn header): the common prefix of two renders with different user messages. Model-agnostic.
pub fn template_prefix(tune: &Tune, system: &str) -> Res<String> {
    let render = |q: &str| -> Res<String> {
        let r = post(tune, "/apply-template", &json!({"messages": [message("system", system), message("user", q)]}), None)?;
        r["prompt"].as_str().map(String::from).ok_or_else(|| Fail::Err("KeyError", "'prompt'".into()))
    };
    let (a, b) = (render("A1")?, render("B2")?);
    let n = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    Ok(head(&a, n).into())
}

/// Read `text` into the cache and leave a checkpoint at its end. Hybrid models (Qwen3.5, LFM2) can only
/// resume from checkpoints, which llama-server makes near the end of each request: so later requests that
/// start with `text` only pay for what follows it. Returns the number of tokens actually read.
pub fn warm_prefix(tune: &Tune, text: &str, cancel: Option<&Cancel>) -> Res<i64> {
    let r = post(tune, "/completion", &json!({"prompt": text, "n_predict": 1, "temperature": 0, "cache_prompt": true}), cancel)?;
    Ok(r["timings"]["prompt_n"].as_i64().unwrap_or(0))
}
