"""The brief, as map -> reduce.

MAP     every personal email and every note is digested ONCE into a few structured items
        ({type, what, date, time, who, amount}) by a small JSON-schema-constrained request, and cached by
        content hash in .cache/digests.json. A nightly refresh only digests mail that is new since the last one.
GUARD   every date, time, amount and name in an item must appear in its source; failures are flagged or dropped.
REDUCE  Python sorts, groups and renders the sections; one tiny optional LLM call drops items that repeat
        another one (cached too). Newsletters / FYI are rule-based: no LLM at all."""
import datetime as dt
import json
import os
import re
import time

from . import llm
from .common import DIGESTS, by_mailbox, annotate_dates, log, msg_time, now_local, sha

TYPES = ("event", "deadline", "action", "info")
PLACEHOLDERS = {"", "n/a", "na", "none", "null", "unknown", "-", "not specified", "not given", "tbd"}


# ---------------------------------------------------------------- digest cache

def load_digests():
    try:
        return json.loads(DIGESTS.read_text())
    except (OSError, ValueError):
        return {}


def save_digests(cache):
    cutoff = (now_local() - dt.timedelta(days=365)).isoformat()
    cache = {k: v for k, v in cache.items() if v.get("used", "9") >= cutoff}
    DIGESTS.parent.mkdir(exist_ok=True)
    tmp = DIGESTS.with_suffix(".tmp")
    tmp.write_text(json.dumps(cache, ensure_ascii=False))
    os.chmod(tmp, 0o600)
    os.replace(tmp, DIGESTS)


# ---------------------------------------------------------------- map inputs

def email_input(m):
    t = msg_time(m)
    return (f"Mailbox: {m['source']}\nSent: {t:%a %Y-%m-%d %H:%M}\nFrom: {m['from']}\n"
            f"Subject: {annotate_dates(m['subject'], t, iso=True)}\n"
            f"Text: {annotate_dates(m['body'], t, iso=True) or '(no text, only the subject)'}")


def note_input(path, mtime, text):
    return f"Note: {path.name} (last edited {mtime:%a %Y-%m-%d})\n{annotate_dates(text, mtime, iso=True)}"


class Job:
    """One thing to digest: an email or a note."""

    def __init__(self, kind, label, text, src, sent, msg=None):
        self.kind, self.label, self.text, self.src, self.sent, self.msg = kind, label, text, src, sent, msg


def jobs_for(msgs, docs):
    jobs = [Job("email", m["subject"][:40], email_input(m), m["source"], msg_time(m), m)
            for m in msgs if not m["bulk"]]
    jobs += [Job("note", p.name[:40], note_input(p, mtime, text), f"notes: {p.name}", mtime)
             for p, mtime, text in docs]
    return jobs


def digest_key(tune, job):
    stage = "note_prompt" if job.kind == "note" else "prompt"
    gkey = "note_grammar" if job.kind == "note" else "grammar"
    return sha(job.kind, tune.text("map", stage), json.dumps(tune.schema("map")), tune.grammar("map", gkey), job.text)


# ---------------------------------------------------------------- map

def parse_items(text):
    """Validate the model's JSON. Returns (items, error)."""
    try:
        data = json.loads(text)
    except ValueError as e:
        return [], f"invalid JSON ({e})"
    items = data.get("items") if isinstance(data, dict) else None
    if not isinstance(items, list):
        return [], "no items list"
    good = []
    for it in items:
        if not isinstance(it, dict) or it.get("type") not in TYPES or not str(it.get("what", "")).strip():
            continue
        if not re.search(r"[1-9]", str(it.get("amount", ""))):  # "EUR 0", "Rs" alone: no real amount
            it.pop("amount", None)
        good.append({k: str(it[k]).strip() for k in ("type", "what", "date", "time", "who", "amount")
                     if str(it.get(k, "")).strip().lower() not in PLACEHOLDERS})
    return good, None


def run_map(tune, jobs, backend, live=None, rebuild=False, use_cache=True):
    """Digest every job, from the cache where possible. Returns ({key: entry}, stats)."""
    cache = load_digests() if use_cache else {}
    out, todo = {}, []
    stamp = now_local().isoformat()
    for j in jobs:
        j.key = digest_key(tune, j)
        if not rebuild and j.key in cache and "items" in cache[j.key]:
            cache[j.key]["used"] = stamp
            out[j.key] = cache[j.key]
        else:
            todo.append(j)
    stats = {"jobs": len(jobs), "cached": len(jobs) - len(todo), "digested": 0, "failed": 0}
    if todo:
        backend.ensure()
        log(f"digesting {len(todo)} new item(s) ({stats['cached']} from the digest cache)")
        schema = tune.schema("map")
        prompts = {"email": tune.text("map", "prompt"), "note": tune.text("map", "note_prompt")}
        grammars = {"email": tune.grammar("map"), "note": tune.grammar("map", "note_grammar")}
        for kind, system in prompts.items():  # leave a cache checkpoint after each shared system prompt
            if any(j.kind == kind for j in todo):
                try:
                    llm.warm_prefix(tune, llm.template_prefix(tune, system))
                except Exception as e:
                    log(f"prefix not cached ({e})")
        if live:
            live.begin("map", len(todo))
        try:
            for j in todo:
                if live:
                    live.next(j.label)
                t0 = time.time()
                mt = tune.stage("map").get("note_max_tokens" if j.kind == "note" else "max_tokens")
                text, timings = llm.chat(tune, "map", [{"role": "system", "content": prompts[j.kind]},
                                                       {"role": "user", "content": j.text}],
                                         schema=schema, grammar=grammars[j.kind], live=live, max_tokens=mt)
                items, err = parse_items(text)
                entry = {"kind": j.kind, "src": j.src, "in": j.text, "items": items, "model": tune.model_name(),
                         "ms": int((time.time() - t0) * 1000), "made": stamp, "used": stamp}
                if err:
                    stats["failed"] += 1
                    log(f"digest failed for {j.label!r}: {err}")
                    entry["error"] = err  # not cached: retried next run
                else:
                    stats["digested"] += 1
                    cache[j.key] = entry
                out[j.key] = entry
        finally:
            if live:
                live.end()
            if use_cache:
                save_digests(cache)
    elif use_cache:
        save_digests(cache)
    return out, stats


# ---------------------------------------------------------------- hallucination guard

def _digits(s):
    return re.sub(r"[,\s]", "", s)


def date_in_source(d, src):
    """Is the date written in the source (resolved relative dates are written as ISO by annotate_dates)?"""
    if d.isoformat() in src:
        return True
    mon = d.strftime("%b").lower()
    full = d.strftime("%B").lower()
    s = src.lower()
    day = str(d.day)
    pats = [rf"\b0?{day}(st|nd|rd|th)?\s*(of\s+)?({mon}|{full})\b", rf"\b({mon}|{full})\.?\s*0?{day}(st|nd|rd|th)?\b",
            rf"\b0?{day}[/.-]0?{d.month}\b", rf"\b0?{d.month}/0?{day}\b"]
    return any(re.search(p, s) for p in pats)


def time_in_source(t, src):
    try:
        h, m = map(int, t.split(":"))
    except ValueError:
        return False
    s = src.lower()
    if re.search(rf"\b0?{h}[:.]{m:02d}\b", s):
        return True
    h12, ap = (h % 12 or 12), ("am" if h < 12 else "pm")
    mins = rf"([:.]{m:02d})?" if m == 0 else rf"[:.]{m:02d}"
    return bool(re.search(rf"\b{h12}{mins}\s*{ap}\b", s) or (h == 12 and m == 0 and "noon" in s))


def guard(item, src):
    """Names of the fields whose value isn't found in the source text."""
    bad = []
    if item.get("date"):
        try:
            if not date_in_source(dt.date.fromisoformat(item["date"]), src):
                bad.append("date")
        except ValueError:
            bad.append("date")
    if item.get("time") and not time_in_source(item["time"], src):
        bad.append("time")
    plain = _digits(src)
    for field in ("amount", "what"):
        for num in re.findall(r"\d[\d,]*(?:\.\d+)?", item.get(field, "")):
            if len(_digits(num)) >= 2 and _digits(num) not in plain and not re.fullmatch(r"20\d\d", num):
                bad.append(field)
                break
    who = item.get("who", "")
    words = re.findall(r"[^\W\d_]{3,}", who) or [who]
    if who and not any(w.lower() in src.lower() for w in words):
        bad.append("who")
    return bad


# ---------------------------------------------------------------- reduce

def collect(digests, jobs, tune):
    """Items with provenance, cleaned, guarded and de-duplicated exactly."""
    mode = tune.stage("reduce").get("guard", "flag")
    items, seen = [], set()
    for j in jobs:
        entry = digests.get(j.key) or {}
        for it in entry.get("items", []):
            it = dict(it, src=j.src, kind=j.kind, sent=j.sent)
            if it.get("date"):
                try:
                    d = dt.date.fromisoformat(it["date"])
                    if not (j.sent.date() - dt.timedelta(days=60) <= d <= j.sent.date() + dt.timedelta(days=400)):
                        raise ValueError
                    it["d"] = d
                except ValueError:
                    it.pop("date")
            bad = guard(it, j.text) if mode != "off" else []
            if bad and mode == "drop":
                continue
            it["bad"] = bad
            words = set(re.findall(r"\w{3,}", it["what"].lower()))
            k = (it["type"] in ("event", "deadline"), it.get("date", ""), " ".join(sorted(words)))
            # the same fact from the same email under another type (small models do this): keep the first
            same = next((o for o in items if o["src"] == it["src"] and o.get("sent") == it["sent"]
                         and o.get("date", "") == it.get("date", "") and words
                         and len(words & set(re.findall(r"\w{3,}", o["what"].lower()))) >= max(1, len(words) // 2)), None)
            if k in seen or same:
                continue
            seen.add(k)
            items.append(it)
    return items


def item_line(it):
    when = f"{it['date']}{' ' + it['time'] if it.get('time') else ''}" if it.get("date") else "undated"
    return f"({when}) {it['type']}: {it['what']}" + (f" — {it['who']}" if it.get("who") else "") + f" [{it['src']}]"


def llm_dedupe(tune, items, backend, live=None):
    """One small request: which items repeat an earlier one? Cached by the item list."""
    if len(items) < 2 or not tune.stage("reduce").get("llm_dedupe"):
        return items
    listing = "\n".join(f"{i}. {item_line(it)}" for i, it in enumerate(items, 1))
    key = "reduce:" + sha(tune.text("reduce"), listing)
    cache = load_digests()
    if key in cache:
        drop = cache[key]["drop"]
    else:
        backend.ensure()
        if live:
            live.begin("reduce", 1)
            live.next("dedupe")
        try:
            text, _ = llm.chat(tune, "reduce", [{"role": "system", "content": tune.text("reduce")},
                                                {"role": "user", "content": listing}],
                               schema=tune.schema("reduce"), grammar=tune.grammar("reduce"), live=live)
            drop = sorted({int(n) for n in json.loads(text).get("drop", []) if 1 <= int(n) <= len(items)})
        except Exception as e:
            log(f"dedupe skipped ({e})")
            return items
        finally:
            if live:
                live.end()
        if len(drop) > len(items) // 2:  # a small model going wild: keep everything
            log(f"dedupe wanted to drop {len(drop)} of {len(items)} items; ignored")
            drop = []
        cache[key] = {"drop": drop, "used": now_local().isoformat()}
        save_digests(cache)
    if drop:
        log(f"dropped {len(drop)} repeated item(s)")
    return [it for i, it in enumerate(items, 1) if i not in drop]


# ---------------------------------------------------------------- render

def fmt_day(d):
    return f"({d:%a %d %b})"


def render_item(it, lead="", tail=""):
    what = it["what"]
    if it.get("amount") and _digits(it["amount"]) not in _digits(what):
        what += f" · {it['amount']}"
    line = f"- {lead}[{it['src']}] {what}" + (f" — {it['who']}" if it.get("who") else "") + tail
    return line + (f" ⚠ unverified: {', '.join(it['bad'])}" if it.get("bad") else "")


def sender_name(s):
    m = re.match(r'\s*"?([^"<]+?)"?\s*<', s)
    return (m.group(1) if m else s).strip()[:40]


def render(items, msgs, digests, jobs, now, cfg, tune):
    today = now.date()
    coming, actions, important, notes = [], [], [], []
    for it in items:
        d = it.get("d")
        if it["type"] in ("event", "deadline") and d:
            if d >= today:
                coming.append(it)
            continue  # already happened
        if it["type"] == "action" or (it["type"] == "deadline" and not d):
            (notes if it["kind"] == "note" else actions).append(it)
        else:
            (notes if it["kind"] == "note" else important).append(it)

    def lead_coming(it):
        t = f" {it['time']}" if it.get("time") else ""
        return f"{fmt_day(it['d'])}{t} {'due · ' if it['type'] == 'deadline' else ''}"

    coming.sort(key=lambda it: (it["d"], it.get("time", "99:99")))
    actions.sort(key=lambda it: (it.get("d") is None, it.get("d") or today))
    important.sort(key=lambda it: it["sent"], reverse=True)
    sections = {
        "Coming up": [render_item(it, lead_coming(it)) for it in coming],
        "Action items": [render_item(it, tail=f", by {fmt_day(it['d'])}{' ' + it['time'] if it.get('time') else ''}"
                                     if it.get("d") else "") for it in actions],
        "Important": [render_item(it) for it in important],
        "From my notes": [render_item(it, f"{fmt_day(it['d'])} " if it.get("d") else "") for it in notes],
        "FYI": fyi(msgs, digests, jobs, cfg, tune),
    }
    return "\n\n".join(f"### {name}\n" + ("\n".join(lines) if lines else "Nothing.") for name, lines in sections.items())


def fyi(msgs, digests, jobs, cfg, tune):
    """Newsletters and notifications, plus personal mail with nothing to report, collapsed per mailbox."""
    n = tune.stage("reduce").get("fyi_senders", 6)
    quiet = {j.msg["key"] for j in jobs if j.kind == "email" and not (digests.get(j.key) or {}).get("items")}
    out = []
    for box, ms in by_mailbox(msgs, cfg):
        bulk = [m for m in ms if m["bulk"]]
        other = [m for m in ms if not m["bulk"] and m["key"] in quiet]
        for label, group in (("newsletters/notifications", bulk), ("other mail, nothing to act on", other)):
            if not group:
                continue
            names = [f"{sender_name(m['from'])} ({m['subject'][:50]})" for m in group[:n]]
            more = f"; +{len(group) - n} more" if len(group) > n else ""
            out.append(f"- [{box}] {len(group)} {label}: {'; '.join(names)}{more}")
    return out


def build_brief(tune, msgs, docs, now, cfg, backend, live=None, use_cache=True):
    """The brief's Markdown body plus stats for the note's header line."""
    jobs = jobs_for(msgs, docs)
    digests, stats = run_map(tune, jobs, backend, live, use_cache=use_cache)
    items = collect(digests, jobs, tune)
    items = llm_dedupe(tune, items, backend, live)
    stats["items"] = len(items)
    stats["flagged"] = sum(bool(it.get("bad")) for it in items)
    return render(items, msgs, digests, jobs, now, cfg, tune), stats
