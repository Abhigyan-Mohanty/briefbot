//! `brief bench`: a llama-bench sweep (models x threads x ubatch) with the launch settings from tune.toml.
use crate::common::*;
use crate::llm::library_path;
use crate::pyjson::{dumps, loads, py_str};
use crate::stats::{cpu_temp, on_battery, power_back, power_now, use_power};
use crate::tune::Tune;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

fn all(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().map(py_str).collect()
}

fn argv(tune: &Tune) -> Vec<String> {
    let sv = |k: &str| tune.s("server", k);
    let exe = rel(&sv("bin")).with_file_name("llama-bench");
    let mut a = vec![exe.to_string_lossy().into_owned()];
    for m in all(tune.get("bench", "models")) {
        a.extend(["-m".into(), rel(&m).to_string_lossy().into_owned()]);
    }
    let b = |k: &str| all(tune.get("bench", k)).join(",");
    let one = |k: &str| tune.s("bench", k);
    for (flag, v) in [
        ("-t", b("threads")), ("-ub", b("ubatch")), ("-p", one("n_prompt")), ("-n", one("n_gen")), ("-r", one("repetitions")), ("-fa", sv("flash_attn")),
        ("-ctk", sv("cache_type_k")), ("-ctv", sv("cache_type_v")), ("--prio", sv("prio")), ("-o", "jsonl".into()),
    ] {
        a.extend([flag.into(), v]);
    }
    if tune.on("server", "device") {
        a.extend(["-dev".into(), sv("device")]);
    }
    a
}

struct Row {
    model: String,
    threads: String,
    ubatch: String,
    prefill: f64,
    generate: f64,
}

pub fn bench(tune: &Tune, dry: bool) -> Res<()> {
    let argv = argv(tune);
    let models = all(tune.get("bench", "models"));
    let missing: Vec<&str> = models.iter().filter(|m| !rel(m).exists()).map(|m| m.as_str()).collect();
    if !missing.is_empty() {
        return quit(format!("Models not found: {}", missing.join(", ")));
    }
    let n = |k: &str| all(tune.get("bench", k)).len();
    println!("{} configurations x {} repetitions; this takes a while.\n  {}", models.len() * n("threads") * n("ubatch"), tune.s("bench", "repetitions"), argv.join(" "));
    if dry {
        return Ok(());
    }
    if on_battery() {
        println!("⚠ on battery: numbers will be much lower than on AC power");
    }
    use_power(&tune.s("runtime", "power_profile"));
    let power = power_now();
    let mut c = Command::new(&argv[0]);
    c.args(&argv[1..]).env("LD_LIBRARY_PATH", library_path(&argv[0])).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = at(argv[0].as_ref(), c.spawn())?;
    let base = |r: &Value| name_of(r["model_filename"].as_str().unwrap_or("?").as_ref());
    let f = |r: &Value, k: &str| r[k].as_f64().unwrap_or(0.0);
    let t = |r: &Value, k: &str| r.get(k).map_or("None".into(), py_str);
    let mut rows = vec![];
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        let Ok(r) = loads(&line?) else { continue };
        let kind = if f(&r, "n_prompt") > 0.0 { "prefill" } else { "generate" };
        println!(
            "  {:<38} t={} ub={} {kind:<8} {:7.1} ± {:.1} tok/s   ({:.0} °C)",
            base(&r), t(&r, "n_threads"), t(&r, "n_ubatch"), f(&r, "avg_ts"), f(&r, "stddev_ts"), cpu_temp().unwrap_or(0.0)
        );
        rows.push(r);
    }
    child.wait()?;
    power_back();
    if rows.is_empty() {
        return quit("llama-bench produced no results (try running the command above by hand).");
    }
    at(&LOGS, std::fs::create_dir_all(&*LOGS))?;
    let out = LOGS.join("bench.jsonl");
    let mut table: Vec<Row> = vec![];
    for r in &rows {
        let mut line = json!({"ts": iso(&now_local()), "power": power});
        if let (Value::Object(l), Value::Object(r)) = (&mut line, r) {
            l.extend(r.clone());
        }
        append_line(&out, &dumps(&line))?;
        let (model, threads, ubatch) = (base(r), t(r, "n_threads"), t(r, "n_ubatch"));
        let i = table.iter().position(|x| x.model == model && x.threads == threads && x.ubatch == ubatch).unwrap_or_else(|| {
            table.push(Row { model, threads, ubatch, prefill: 0.0, generate: 0.0 });
            table.len() - 1
        });
        *(if f(r, "n_prompt") > 0.0 { &mut table[i].prefill } else { &mut table[i].generate }) = f(r, "avg_ts");
    }
    table.sort_by(|a, b| b.prefill.total_cmp(&a.prefill));
    println!("\n| model | threads | ubatch | prefill tok/s | generate tok/s | 5k-token prompt |\n|---|---|---|---|---|---|");
    for r in &table {
        let (p, five) = if r.prefill > 0.0 { (format!("{:.1}", r.prefill), format!("{:.0} s", 5000.0 / r.prefill)) } else { ("-".into(), "-".into()) };
        println!("| {} | {} | {} | {p} | {:.1} | {five} |", r.model, r.threads, r.ubatch, r.generate);
    }
    println!("\nSaved to {}. Put the winner in tune.toml ([model] path, [server] threads/ubatch).", out.display());
    Ok(())
}
