"""`brief eval`: score the digest (MAP) stage of the current config on hand-checked emails in eval/cases/.

Each case is one JSON file: the email (source, from, subject, date, body) and the facts its digest MUST contain
("must": ["2026-12-11", "4,500", "hostel fee"]) and must NOT contain ("forbid"). Everything stays on this laptop.
Metrics: recall of must-have facts, hallucinated fields (hallucination guard + forbid hits), invalid outputs, speed."""
import json
import re
import sys
import time

from . import pipeline
from .common import LOGS, ROOT, msg_time, now_local
from .fetch import load_cache

CASES = ROOT / "eval" / "cases"


def norm(s):
    return re.sub(r"[,\s]+", " ", str(s).lower()).strip()


def load_cases():
    cases = []
    for p in sorted(CASES.glob("*.json")):
        c = json.loads(p.read_text())
        c.setdefault("id", p.stem)
        c.setdefault("bulk", False)
        c.setdefault("seen", c.get("date"))
        cases.append(c)
    return cases


def init(n):
    """Write stubs for the newest N personal emails in the local mail cache; you fill in `must`."""
    CASES.mkdir(parents=True, exist_ok=True)
    have = {p.stem for p in CASES.glob("*.json")}
    msgs = sorted((m for m in load_cache().values() if not m["bulk"]), key=msg_time, reverse=True)
    made = 0
    for m in msgs:
        if made >= n:
            break
        if m["key"] in have:
            continue
        stub = {"id": m["key"], "source": m["source"], "from": m["from"], "subject": m["subject"],
                "date": m["date"] or m["seen"], "body": m["body"],
                "must": [], "forbid": [],
                "help": "must: facts the digest has to contain (ISO dates like 2026-12-11, times like 16:00, "
                        "amounts, key words). forbid: things it must not say. Leave must empty if the email "
                        "should produce no items."}
        p = CASES / f"{m['key']}.json"
        p.write_text(json.dumps(stub, indent=2, ensure_ascii=False))
        p.chmod(0o600)
        made += 1
    print(f"Wrote {made} stubs to {CASES}. Fill in \"must\" (and \"forbid\") in each, then run: brief eval")


def run(tune, backend, live=None):
    cases = load_cases()
    if not cases:
        sys.exit(f"No cases in {CASES}. Create some with: brief eval init --n 40")
    jobs = [pipeline.Job("email", c["subject"][:40], pipeline.email_input(c), c["source"], msg_time(c), c)
            for c in cases]
    t0 = time.time()
    digests, stats = pipeline.run_map(tune, jobs, backend, live, use_cache=False)
    secs = time.time() - t0
    found = total = halluc = invalid = empty_ok = empty_total = 0
    print(f"\n{'case':<20} {'recall':>7} {'halluc':>7}  items")
    for c, j in zip(cases, jobs):
        e = digests.get(j.key, {})
        if e.get("error"):
            invalid += 1
        items = e.get("items", [])
        text = norm(" ".join(" ".join(it.values()) for it in items))
        must = [norm(f) for f in c.get("must", [])]
        hit = sum(f in text for f in must)
        bad = sum(len(pipeline.guard(it, j.text)) for it in items) + sum(norm(f) in text for f in c.get("forbid", []))
        if not must:
            empty_total += 1
            empty_ok += not items
        found, total, halluc = found + hit, total + len(must), halluc + bad
        rec = f"{hit}/{len(must)}" if must else ("ok" if not items else "noisy")
        print(f"{c['id'][:20]:<20} {rec:>7} {bad:>7}  " + "; ".join(pipeline.item_line(dict(it, src=c['source']))
                                                                   for it in items)[:150])
    t = live.totals.get("map", {}) if live else {}
    pps = t.get("prompt_tokens", 0) / (t["prompt_ms"] / 1000) if t.get("prompt_ms") else 0
    summary = {"ts": now_local().isoformat(), "model": tune.model_name(), "profile": tune.profile,
               "config_hash": tune.hash(), "cases": len(cases),
               "recall": round(found / total, 3) if total else None,
               "hallucinated_fields": halluc, "invalid": invalid,
               "no_item_cases_clean": f"{empty_ok}/{empty_total}",
               "s_per_email": round(secs / len(cases), 2), "prefill_tok_s": round(pps, 1),
               "gen_tokens": t.get("gen_tokens", 0)}
    print(f"\nrecall {summary['recall']}  hallucinated fields {halluc}  invalid {invalid}  "
          f"no-item cases clean {empty_ok}/{empty_total}  {summary['s_per_email']} s/email  "
          f"({tune.model_name()}, profile {tune.profile or '-'})")
    LOGS.mkdir(exist_ok=True)
    with open(LOGS / "eval.jsonl", "a") as f:
        f.write(json.dumps(summary) + "\n")
    return summary
