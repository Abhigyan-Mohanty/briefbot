"""Paths, logging, dates and other small helpers shared by every module."""
import datetime as dt
import hashlib
import os
import re
import subprocess
import sys
import threading
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CONFIG = ROOT / "config.toml"      # mail sources and folders
TUNE = ROOT / "tune.toml"          # every LLM knob
CACHE_DIR = ROOT / ".cache"
CACHE = CACHE_DIR / "mail.json"
DIGESTS = CACHE_DIR / "digests.json"  # per-email / per-note digests, cached by content hash
PROFILES = ROOT / "profiles"      # browser sign-ins for web sources
LOGS = ROOT / "logs"
RUNS = LOGS / "runs.jsonl"         # one line per run: config hash, tokens, speeds, durations
SLOTS = CACHE_DIR / "slots"        # saved prompt caches: instant assistant start-up
ERRORS = CACHE_DIR / "errors.json"  # last fetch problems, shown to the assistant
UNIT = "brief"                     # systemd user units: brief.service + brief.timer
os.environ.setdefault("PLAYWRIGHT_BROWSERS_PATH", str(ROOT / "bin" / "ms-playwright"))

MAX_MESSAGES = 100   # newest N per IMAP source per fetch
GMAIL_PAGES = 4      # x50 rows
BODY_CHARS = 400     # excerpt per personal email; newsletters get one line
DOC_CHARS = 4_000    # per document
KEEP_DAYS = 21       # mail cache retention
INDEX_BUDGET = 12_000  # chars of the one-line-per-email index in the assistant's prompt
TOP_EMAILS, TOP_NOTES = 5, 2  # retrieved and attached per question

MONTHS = "Jan Feb Mar Apr May Jun Jul Aug Sep Oct Nov Dec".split()
WEEKDAYS = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"]
BULK_SENDER = re.compile(r"no-?reply|newsletter|notifications?@|news@|updates?@|mailer|marketing|digest", re.I)


class LoginNeeded(Exception):
    pass


_log_buffer = threading.local()  # background start-up work in `brief chat` logs here, not over the prompt
_log_hook = None                 # set by the live stats panel so log lines don't tear it


def log(msg):
    lines = getattr(_log_buffer, "lines", None)
    if lines is not None:
        lines.append(msg)
    elif _log_hook:
        _log_hook(f"[brief] {msg}")
    else:
        print(f"[brief] {msg}", file=sys.stderr, flush=True)


def set_log_hook(fn):
    global _log_hook
    _log_hook = fn


def notify(msg):
    """Desktop notification when running unattended (nightly timer)."""
    if not sys.stdout.isatty():
        try:
            subprocess.run(["notify-send", "-a", "Briefer", "Briefer", msg], capture_output=True, timeout=10)
        except Exception:
            pass


def now_local():
    return dt.datetime.now().astimezone().replace(microsecond=0)


def load_config():
    return tomllib.loads(CONFIG.read_text()) if CONFIG.exists() else {}


def cfg_path(cfg, key, default):
    return Path(cfg.get(key, default)).expanduser()


def rel(path):
    """A path from tune.toml: relative to this folder unless absolute."""
    p = Path(path).expanduser()
    return p if p.is_absolute() else ROOT / p


def week_of(now):
    mon = (now - dt.timedelta(days=now.weekday())).replace(hour=0, minute=0, second=0)
    return mon, mon + dt.timedelta(days=6)


def window_start(now):
    """The whole week, or the last 7 days if that's longer."""
    return min(now - dt.timedelta(days=7), week_of(now)[0])


def note_path(notes_dir, now):
    year, week, _ = now.isocalendar()
    mon, sun = week_of(now)
    return notes_dir / f"{year}-W{week:02d} ({mon:%b %d} - {sun:%b %d}).md"


def make_msg(source, sender, subject, date, bulk, body, uid=""):
    ident = uid or f"{sender}|{subject}|{date.isoformat() if date else ''}"
    return {"key": hashlib.sha1(f"{source}|{ident}".encode()).hexdigest()[:16], "source": source,
            "from": sender, "subject": subject, "date": date.isoformat() if date else None,
            "bulk": bulk, "body": body}


def msg_time(m):
    return dt.datetime.fromisoformat(m["date"] or m["seen"])


def sha(*parts, n=16):
    return hashlib.sha1("\x1f".join(str(p) for p in parts).encode()).hexdigest()[:n]


# ---------------------------------------------------------------- dates

RELATIVE = re.compile(r"(?<!next )\b(today|tonight|tomorrow|" + "|".join(WEEKDAYS) + r")\b", re.I)


def annotate_dates(text, ref, iso=False):
    """'by Wednesday' -> 'by Wednesday (Wed 09 Dec)' (or '(2026-12-09)' with iso), relative to when the
    text was written. Small models get this arithmetic wrong surprisingly often, so do it in code."""
    d0 = ref.date()

    def sub(m):
        word = m.group(0).lower()
        if word in ("today", "tonight"):
            d = d0
        elif word == "tomorrow":
            d = d0 + dt.timedelta(days=1)
        else:
            d = d0 + dt.timedelta(days=(WEEKDAYS.index(word) - d0.weekday()) % 7)
        return f"{m.group(0)} ({d.isoformat() if iso else f'{d:%a %d %b}'})"

    return RELATIVE.sub(sub, text)


def week_header(now):
    days = ", ".join(f"{now + dt.timedelta(days=i):%A = %d %b}" for i in range(1, 8))
    return [f"TODAY: {now:%A %d %b %Y}", f"NEXT 7 DAYS: {days}"]


def by_mailbox(msgs, cfg):
    """[(mailbox, [msgs])] in config.toml order, newest first within each."""
    order = [s.get("name", "?") for s in cfg.get("source", [])]
    groups = {}
    for m in msgs:
        groups.setdefault(m["source"], []).append(m)
    return sorted(groups.items(), key=lambda kv: order.index(kv[0]) if kv[0] in order else len(order))


def email_entry(m, body=True):
    t = msg_time(m)
    if m["bulk"]:
        return f"- [newsletter] {t:%a %d %b} | {m['from']}: {m['subject']}"
    line = f"- sent {t:%a %d %b} | From: {m['from']} | Subject: {annotate_dates(m['subject'], t)}"
    return line + (f"\n    {annotate_dates(m['body'], t)}" if body and m["body"] else "")
