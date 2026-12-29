//! `brief eval`: score the digest (MAP) stage of the current config on hand-checked emails in eval/cases/.
//!
//! Each case is one JSON file: the email (source, from, subject, date, body) and the facts its digest MUST contain
//! ("must": ["2026-12-11", "4,500", "hostel fee"]) and must NOT contain ("forbid"). Everything stays on this laptop.
//! Metrics: recall of must-have facts, hallucinated fields (hallucination guard + forbid hits), invalid outputs, speed.
use crate::backend::Backend;
use crate::common::*;
use crate::fetch::load_cache;
use crate::pipeline::{guard, item_line, items_of, run_map, Job, Source};
use crate::pyjson::{dumps, dumps_indent, loads, py_str};
use crate::pytext::{head, is_space};
use crate::stats::{per_second, Live};
use crate::tune::Tune;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Instant;

static CASES: LazyLock<PathBuf> = LazyLock::new(|| ROOT.join("eval/cases"));

/// Lower case, with commas and blanks as single spaces.
fn norm(t: &str) -> String {
    t.to_lowercase().split(|c| c == ',' || is_space(c)).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

fn case_files() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = list(&CASES).into_iter().filter(|p| p.extension().is_some_and(|e| e == "json")).collect();
    v.sort();
    v
}
fn stem(p: &PathBuf) -> String {
    p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Write stubs for the newest N personal emails in the local mail cache; you fill in `must`.
pub fn init(n: i64) -> Res<()> {
    at(&CASES, fs::create_dir_all(&*CASES))?;
    let have: Vec<String> = case_files().iter().map(stem).collect();
    let mut msgs: Vec<Obj> = load_cache()?.values().filter_map(Value::as_object).filter(|m| !yes(m, "bulk")).cloned().collect();
    newest_first(&mut msgs);
    let mut made = 0;
    for m in msgs.iter().filter(|m| !have.iter().any(|h| h == s(m, "key"))).take(n.max(0) as usize) {
        let date = if yes(m, "date") { &m["date"] } else { &m["seen"] };
        let stub = json!({
            "id": m["key"], "source": m["source"], "from": m["from"], "subject": m["subject"], "date": date, "body": m["body"], "must": [], "forbid": [],
            "help": "must: facts the digest has to contain (ISO dates like 2026-12-11, times like 16:00, amounts, key words). \
                     forbid: things it must not say. Leave must empty if the email should produce no items.",
        });
        let p = CASES.join(format!("{}.json", s(m, "key")));
        at(&p, fs::write(&p, dumps_indent(&stub, 2)))?;
        only_mine(&p)?;
        made += 1;
    }
    println!("Wrote {made} stubs to {}. Fill in \"must\" (and \"forbid\") in each, then run: brief eval", CASES.display());
    Ok(())
}

pub fn eval(tune: &Tune, backend: &mut Backend, live: &Live) -> Res<Value> {
    let mut cases = vec![];
    for p in case_files() {
        let Value::Object(mut c) = loads(&read_text(&p)?)? else { continue };
        c.entry("id").or_insert_with(|| json!(stem(&p)));
        let date = c.get("date").cloned().unwrap_or(Value::Null);
        c.entry("seen").or_insert(date);
        cases.push(c);
    }
    if cases.is_empty() {
        return quit(format!("No cases in {}. Create some with: brief eval init --n 40", CASES.display()));
    }
    let mut jobs: Vec<Job> = cases.iter().map(Job::email).collect();
    let t0 = Instant::now();
    let (digests, _) = run_map(tune, &mut jobs, backend, live, false, false)?;
    let secs = t0.elapsed().as_secs_f64();
    let (mut found, mut total, mut halluc, mut invalid, mut empty_ok, mut empty_total) = (0, 0, 0, 0, 0, 0);
    println!("\n{:<20} {:>7} {:>7}  items", "case", "recall", "halluc");
    for (c, j) in cases.iter().zip(&jobs) {
        let e = digests.get(&j.key);
        invalid += e.is_some_and(|e| e.get("error").is_some()) as usize;
        let items = items_of(e);
        let words: Vec<String> = items.iter().filter_map(Value::as_object).flat_map(|i| i.values().map(py_str)).collect();
        let text = norm(&words.join(" "));
        let facts = |k: &str| -> Vec<String> { c.get(k).and_then(Value::as_array).into_iter().flatten().map(|f| norm(&py_str(f))).collect() };
        let hits = |f: &[String]| f.iter().filter(|x| text.contains(*x)).count();
        let must = facts("must");
        let hit = hits(&must);
        let source = Source::new(&j.text);
        let bad = items.iter().map(|it| guard(it, &source).len()).sum::<usize>() + hits(&facts("forbid"));
        let score = if !must.is_empty() {
            format!("{hit}/{}", must.len())
        } else {
            empty_total += 1;
            empty_ok += items.is_empty() as usize;
            if items.is_empty() { "ok" } else { "noisy" }.into()
        };
        found += hit;
        total += must.len();
        halluc += bad;
        let shown: Vec<String> = items.iter().map(|it| item_line(it, s(c, "source"))).collect();
        println!("{:<20} {score:>7} {bad:>7}  {}", head(&text_or(c, "id", ""), 20), head(&shown.join("; "), 150));
    }
    let t = live.totals_of("map");
    let summary = json!({
        "ts": iso(&now_local()), "model": tune.model_name(), "profile": tune.profile, "config_hash": tune.hash(), "cases": cases.len(),
        "recall": if total > 0 { json!(round(found as f64 / total as f64, 3)) } else { Value::Null },
        "hallucinated_fields": halluc, "invalid": invalid, "no_item_cases_clean": format!("{empty_ok}/{empty_total}"),
        "s_per_email": round(secs / cases.len() as f64, 2), "prefill_tok_s": round(per_second(t.prompt_tokens, t.prompt_ms), 1), "gen_tokens": t.gen_tokens,
    });
    println!(
        "\nrecall {}  hallucinated fields {halluc}  invalid {invalid}  no-item cases clean {empty_ok}/{empty_total}  {} s/email  ({}, profile {})",
        py_str(&summary["recall"]), py_str(&summary["s_per_email"]), tune.model_name(), if tune.profile.is_empty() { "-" } else { &tune.profile }
    );
    at(&LOGS, fs::create_dir_all(&*LOGS))?;
    append_line(&LOGS.join("eval.jsonl"), &dumps(&summary))?;
    Ok(summary)
}
