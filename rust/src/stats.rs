//! Live stats in the terminal, CPU/thermal readings from /sys, power profile switching, logs/runs.jsonl.
use crate::cleanup::{self, POWER};
use crate::common::*;
use crate::pyjson::dumps;
use crate::pytext::head;
use crate::tune::Tune;
use serde_json::{json, Value};
use std::fs;
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

// ---------------------------------------------------------------- system readings

fn read(p: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(p).ok().map(|t| t.trim().to_string())
}
fn starts(p: &Path, with: &str) -> bool {
    name_of(p).starts_with(with)
}

/// Mean current and highest possible clock.
fn cpu_ghz() -> Option<(f64, f64)> {
    let (mut cur, mut top) = (vec![], 0.0f64);
    for d in list(Path::new("/sys/devices/system/cpu")).iter().filter(|p| starts(p, "cpu")) {
        let f = |n: &str| read(d.join("cpufreq").join(n)).and_then(|t| t.parse::<f64>().ok());
        if let (Some(c), Some(t)) = (f("scaling_cur_freq"), f("cpuinfo_max_freq")) {
            cur.push(c);
            top = top.max(t);
        }
    }
    (!cur.is_empty()).then(|| (cur.iter().sum::<f64>() / cur.len() as f64 / 1e6, top / 1e6))
}

pub fn cpu_temp() -> Option<f64> {
    let zones = list(Path::new("/sys/class/thermal"));
    let z = zones.iter().filter(|p| starts(p, "thermal_zone")).find(|z| read(z.join("type")).as_deref() == Some("x86_pkg_temp"))?;
    read(z.join("temp"))?.parse::<f64>().ok().map(|t| t / 1000.0)
}

/// PID of the llama-server listening on `port` (we may not have started it ourselves).
fn server_pid(port: &str) -> Option<i32> {
    list(Path::new("/proc")).iter().find_map(|p| {
        let pid = name_of(p).parse().ok()?;
        let cmd = fs::read(p.join("cmdline")).ok()?;
        let mut parts = cmd.split(|b| *b == 0);
        (parts.next()?.ends_with(b"llama-server") && parts.any(|a| a == port.as_bytes())).then_some(pid)
    })
}

fn rss_gb(pid: i32) -> Option<f64> {
    let t = read(format!("/proc/{pid}/status"))?;
    let l = t.lines().find(|l| l.starts_with("VmRSS:"))?;
    l.split_whitespace().nth(1)?.parse::<f64>().ok().map(|k| k / 1e6)
}

pub fn on_battery() -> bool {
    let all = list(Path::new("/sys/class/power_supply"));
    all.iter().find(|p| read(p.join("type")).as_deref() == Some("Mains")).is_some_and(|p| read(p.join("online")).as_deref() == Some("0"))
}

/// The power profile in use.
pub fn power_now() -> String {
    run(&["powerprofilesctl", "get"], 5).map(|d| d.out.trim().to_string()).unwrap_or_else(|_| "?".into())
}

/// Switch to e.g. `performance` for the duration of a run; cleanup::restore_power puts the old one back.
pub fn use_power(want: &str) {
    if want.is_empty() {
        return;
    }
    let change = || -> Res<()> {
        let before = run(&["powerprofilesctl", "get"], 5)?.out.trim().to_string();
        if !before.is_empty() && before != want {
            *lock(&POWER) = Some(before.clone());
            let r = run(&["powerprofilesctl", "set", want], 5)?;
            if !r.ok {
                return fail(format!("Command '['powerprofilesctl', 'set', '{want}']' returned non-zero exit status {}.", r.code));
            }
            log(format!("power profile: {before} -> {want} (restored afterwards)"));
        }
        Ok(())
    };
    if let Err(e) = change() {
        log(format!("power profile not changed ({e})"));
        *lock(&POWER) = None;
    }
}

// ---------------------------------------------------------------- live panel

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Panel,
    Plain,
    Off,
}

#[derive(Default, Clone)]
pub struct Totals {
    pub calls: i64,
    pub prompt_tokens: i64,
    pub cached_tokens: i64,
    pub prompt_ms: f64,
    pub gen_tokens: i64,
    pub gen_ms: f64,
    pub wall_s: f64,
}

pub fn per_second(n: i64, ms: f64) -> f64 {
    if ms > 0.0 {
        n as f64 / (ms / 1000.0)
    } else {
        0.0
    }
}

#[derive(Default)]
struct Request {
    total: i64,
    processed: i64,
    cache: i64,
    pp_ms: f64,
    gen: i64,
    gen_t0: Option<Instant>,
    gen_tps: f64,
}

struct Inner {
    tune: Arc<Tune>,
    stage: String,
    label: String,
    step: usize,
    steps: usize,
    stage_t0: Instant,
    req: Option<Request>,
    totals: Vec<(String, Totals)>,
    drawn: usize,
    last: Option<Instant>,
    pid: Option<i32>,
    power: String,
}

/// A few status lines redrawn in place on stderr ('panel'), one '\r' line ('plain'), or nothing.
/// Also accumulates per-stage token counts and timings for runs.jsonl.
pub struct Live {
    mode: Mode,
    pub t0: Instant,
    x: Mutex<Inner>,
}

fn bar(done: i64, total: i64) -> String {
    const W: i64 = 16;
    let f = if total == 0 { 0 } else { (W * done / total).clamp(0, W) } as usize;
    "█".repeat(f) + &"░".repeat(W as usize - f)
}
fn int(v: &Value, k: &str) -> i64 {
    v[k].as_i64().or_else(|| v[k].as_f64().map(|f| f as i64)).unwrap_or(0)
}
fn num(v: &Value, k: &str) -> f64 {
    v[k].as_f64().unwrap_or(0.0)
}
fn width() -> usize {
    // SAFETY: TIOCGWINSZ fills the zeroed winsize.
    unsafe {
        let mut w: libc::winsize = std::mem::zeroed();
        if libc::ioctl(2, libc::TIOCGWINSZ, &mut w) == 0 && w.ws_col > 0 {
            return w.ws_col as usize;
        }
    }
    200
}

impl Live {
    pub fn new(tune: &Arc<Tune>, mode: Option<&str>) -> Arc<Self> {
        let set = tune.s("runtime", "live_stats");
        let mode = match mode.unwrap_or(&set) {
            "auto" if std::io::stderr().is_terminal() => Mode::Panel,
            "auto" | "off" => Mode::Off,
            "plain" => Mode::Plain,
            _ => Mode::Panel,
        };
        let now = Instant::now();
        let x = Inner {
            tune: tune.clone(), stage: String::new(), label: String::new(), step: 0, steps: 0, stage_t0: now, req: None, totals: vec![], drawn: 0, last: None,
            pid: None, power: String::new(),
        };
        let live = Arc::new(Live { mode, t0: now, x: Mutex::new(x) });
        if mode != Mode::Off {
            let l = live.clone();
            set_log_hook(Some(Arc::new(move |m: &str| l.print(m))));
        }
        live
    }
    pub fn set_tune(&self, t: &Arc<Tune>) {
        lock(&self.x).tune = t.clone();
    }
    pub fn set_power(&self, p: String) {
        lock(&self.x).power = p;
    }

    // stage bookkeeping
    pub fn begin(&self, stage: &str, steps: usize) {
        let mut x = lock(&self.x);
        (x.stage, x.step, x.steps, x.stage_t0) = (stage.into(), 0, steps, Instant::now());
        x.totals();
    }
    pub fn end(&self) {
        let mut x = lock(&self.x);
        let took = round(x.stage_t0.elapsed().as_secs_f64(), 2);
        x.totals().wall_s += took;
        self.clear(&mut x);
    }
    pub fn next(&self, label: &str) {
        let mut x = lock(&self.x);
        x.step += 1;
        x.label = label.into();
        x.req = Some(Request::default());
        self.draw(&mut x, true);
    }

    // streaming updates from llm::chat
    pub fn progress(&self, p: &Value) {
        let mut x = lock(&self.x);
        let r = x.req.get_or_insert_default();
        (r.total, r.processed, r.cache, r.pp_ms) = (int(p, "total"), int(p, "processed"), int(p, "cache"), num(p, "time_ms"));
        self.draw(&mut x, false);
    }
    pub fn token(&self, timings: &Value) {
        let mut x = lock(&self.x);
        let r = x.req.get_or_insert_default();
        r.gen_t0.get_or_insert_with(Instant::now);
        r.gen = timings["predicted_n"].as_i64().unwrap_or(r.gen + 1);
        if num(timings, "predicted_per_second") > 0.0 {
            r.gen_tps = num(timings, "predicted_per_second");
        }
        self.draw(&mut x, false);
    }
    /// Final timings of one request (llama-server's `timings` object).
    pub fn done(&self, t: &Value) {
        let mut x = lock(&self.x);
        let s = x.totals();
        s.calls += 1;
        s.prompt_tokens += int(t, "prompt_n");
        s.cached_tokens += int(t, "cache_n");
        s.prompt_ms += round(num(t, "prompt_ms"), 1);
        s.gen_tokens += int(t, "predicted_n");
        s.gen_ms += round(num(t, "predicted_ms"), 1);
    }

    // drawing
    fn draw(&self, x: &mut Inner, force: bool) {
        if self.mode == Mode::Off || (!force && x.last.is_some_and(|l| l.elapsed().as_millis() < 250)) {
            return;
        }
        x.last = Some(Instant::now());
        let ls = x.lines(self.t0);
        let out = if self.mode == Mode::Plain {
            let d = Request::default();
            let r = x.req.as_ref().unwrap_or(&d);
            let l = format!("\r\x1b[K[{} {}/{}] prefill {}/{}  gen {}  {}", x.stage, x.step, x.steps, r.processed, r.total, r.gen, ls[3].trim());
            x.drawn = 1;
            head(&l, 200).to_string()
        } else {
            let up = if x.drawn > 0 { "\x1b[F".repeat(x.drawn - 1) + "\r" } else { String::new() };
            let w = width() - 1;
            x.drawn = ls.len();
            format!("{up}\x1b[J{}", ls.each_ref().map(|l| head(l, w)).join("\n"))
        };
        let _ = std::io::stderr().write_all(out.as_bytes());
    }
    fn clear(&self, x: &mut Inner) {
        if x.drawn > 0 {
            let up = if self.mode == Mode::Panel { "\x1b[F".repeat(x.drawn - 1) } else { String::new() };
            let _ = std::io::stderr().write_all(format!("{up}\r\x1b[J").as_bytes());
            x.drawn = 0;
        }
    }
    fn print(&self, msg: &str) {
        let mut x = lock(&self.x);
        self.clear(&mut x);
        eprint_line(msg);
        if x.req.is_some() {
            self.draw(&mut x, true);
        }
    }
    pub fn close(&self) {
        self.clear(&mut lock(&self.x));
        set_log_hook(None);
    }

    pub fn totals_of(&self, stage: &str) -> Totals {
        lock(&self.x).totals.iter().find(|t| t.0 == stage).map(|t| t.1.clone()).unwrap_or_default()
    }
    pub fn summary(&self) -> Vec<String> {
        let x = lock(&self.x);
        let line = |(stage, t): &(String, Totals)| {
            format!(
                "{stage}: {} calls, read {} tok ({:.1} tok/s, {} from cache), wrote {} tok ({:.1} tok/s), {:.0}s",
                t.calls, commas(t.prompt_tokens), per_second(t.prompt_tokens, t.prompt_ms), commas(t.cached_tokens), commas(t.gen_tokens),
                per_second(t.gen_tokens, t.gen_ms), t.wall_s
            )
        };
        x.totals.iter().filter(|t| t.1.calls > 0).map(line).collect()
    }
}

impl Inner {
    /// The current stage's totals.
    fn totals(&mut self) -> &mut Totals {
        let name = if self.stage.is_empty() { "?" } else { &self.stage };
        let i = self.totals.iter().position(|t| t.0 == name).unwrap_or_else(|| {
            self.totals.push((name.into(), Totals::default()));
            self.totals.len() - 1
        });
        &mut self.totals[i].1
    }

    fn lines(&mut self, t0: Instant) -> [String; 4] {
        let d = Request::default();
        let r = self.req.as_ref().unwrap_or(&d);
        let port = self.tune.s("server", "port");
        self.pid = self.pid.or_else(|| server_pid(&port));
        let or = |t: &str, d: &str| if t.is_empty() { d.to_string() } else { t.to_string() };
        let of = if self.steps > 0 { format!(" {}/{}", self.step, self.steps) } else { String::new() };
        let first = format!(
            " stage: {}{of}{}   model: {}   profile: {}   power: {}",
            self.stage, head(&format!(" {}", self.label), 40), self.tune.model_name(), or(&self.tune.profile, "-"), or(&self.power, "-")
        );
        let pps = per_second((r.processed - r.cache).max(0), r.pp_ms);
        let left = (r.total - r.processed).max(0);
        let eta = if pps > 0.0 && left > 0 { format!("ETA {:.0} s", left as f64 / pps) } else { String::new() };
        let pre = format!(
            " prefill  {}  {} / {} tok   {pps:5.1} tok/s   {eta}   cache reused {} tok",
            bar(r.processed, r.total), commas(r.processed), commas(r.total), commas(r.cache)
        );
        let own = r.gen_t0.filter(|_| r.gen > 0).map_or(0.0, |t| r.gen as f64 / t.elapsed().as_secs_f64().max(1e-9));
        let gen = format!(" generate  {} tok   {:4.1} tok/s", r.gen, if r.gen_tps > 0.0 { r.gen_tps } else { own });
        let (ghz, temp) = (cpu_ghz(), cpu_temp());
        let hot = temp.is_some_and(|t| t >= 90.0) || ghz.is_some_and(|(c, top)| c < 0.5 * top);
        let mut sys = ghz.map_or(" cpu ?".into(), |g| format!(" cpu {:.1} GHz", g.0));
        sys += &temp.map_or(String::new(), |t| format!("  {t:.0} °C"));
        sys += if hot { "  ⚠ throttling" } else { "" };
        sys += &self.pid.and_then(rss_gb).map_or(String::new(), |g| format!("     ram {g:.1} GB (rss)"));
        sys += &format!("     ctx {} / {}     {:.0}s", commas(r.total + r.gen), commas(self.tune.i("server", "ctx")), t0.elapsed().as_secs_f64());
        [first, pre, gen, sys]
    }
}

/// Append one line to logs/runs.jsonl, so tuning changes can be compared over time.
pub fn record_run(cmd: &str, tune: &Tune, live: &Live, extra: Value) -> Res<()> {
    hold_if_quitting();
    at(&LOGS, fs::create_dir_all(&*LOGS))?;
    let x = lock(&live.x);
    let mut stages = Obj::new();
    for (k, t) in &x.totals {
        stages.insert(k.clone(), json!({"calls": t.calls, "prompt_tokens": t.prompt_tokens, "cached_tokens": t.cached_tokens, "prompt_ms": t.prompt_ms,
                                        "gen_tokens": t.gen_tokens, "gen_ms": t.gen_ms, "wall_s": t.wall_s}));
    }
    let mut row = json!({
        "ts": iso(&now_local()), "cmd": cmd, "profile": tune.profile, "sets": tune.sets, "config_hash": tune.hash(), "launch_hash": tune.launch_hash(),
        "model": tune.model_name(), "threads": tune.get("server", "threads"), "ubatch": tune.get("server", "ubatch"), "power": x.power, "temp_c": cpu_temp(),
        "total_s": round(live.t0.elapsed().as_secs_f64(), 1), "stages": stages,
    });
    if let (Value::Object(r), Value::Object(e)) = (&mut row, extra) {
        r.extend(e);
    }
    append_line(&RUNS, &dumps(&row))
}

/// The power profile for a run on this machine, and what to show for it.
pub fn power_for(tune: &Tune, live: &Live) {
    use_power(&tune.s("runtime", "power_profile"));
    live.set_power(power_now());
}
pub fn power_back() {
    cleanup::restore_power();
}
