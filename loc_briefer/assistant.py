"""The personal assistant behind `brief chat` / `brief ask`: context, keyword retrieval, and the saved
prompt cache that makes start-up instant."""
import datetime as dt
import fcntl
import hashlib
import json
import re
import threading
import time

from . import llm, phone
from .common import (CACHE, ERRORS, INDEX_BUDGET, SLOTS, TOP_EMAILS, TOP_NOTES, WEEKDAYS, _log_buffer,
                     annotate_dates, by_mailbox, cfg_path, email_entry, log, msg_time, note_path, now_local,
                     week_header, week_of)
from .fetch import fetch_quietly, load_cache, read_docs

STOPWORDS = set("""the and for are was were been you your what when where who which how does did any have has with
from about this that there their them its please tell show list give all can could would should will mail
mails email emails message messages inbox week some get got need know""".split())


SYNONYMS = {"pay": ("fee", "due", "invoice", "payment", "bill"), "payment": ("fee", "due", "invoice"),
            "meeting": ("meet", "call", "seminar"), "flight": ("booking", "airport", "departs"),
            "deadline": ("due", "eod", "by"), "trip": ("travel", "flight", "booking"), "money": ("fee", "invoice", "inr")}


def chunks(text, size=600):
    out, cur = [], ""
    for para in text.split("\n\n"):
        if cur and len(cur) + len(para) > size:
            out.append(cur)
            cur = ""
        cur = f"{cur}\n\n{para}".strip()
    return out + ([cur] if cur else [])


EMAILS_MARK = "=== EMAILS:"  # warm_cache leaves a cache checkpoint at the start of these sections
NOTES_MARK = "=== NOTES:"

# What the assistant sees: `brief chat --context MODE`, /context MODE in chat, [stage.chat] context in tune.toml.
MODES = {"plain": "just the model, no mail or notes",
         "notes": "your notes folder",
         "all": "your mail and notes",
         "agent": "the phone agent: it can use tools on the phone"}  # handled by agent.py, not llama-server


ALIASES = {"none": "plain", "chat": "plain", "note": "notes", "mail": "all", "mails": "all", "email": "all",
           "phone": "agent"}


def check_mode(mode):
    mode = ALIASES.get(mode, mode)
    if mode not in MODES:
        raise SystemExit(f"context must be one of {', '.join(MODES)}, not {mode!r}")
    return mode


def note_corpus(docs):
    return [{"kind": "note", "box": "", "name": p.name, "text": c, "head": p.name.lower(), "body": c.lower()}
            for p, mtime, text in docs for c in chunks(annotate_dates(text, mtime))]


def plain_context(cfg, now, tune):
    """No mail, no notes: the instructions and today's date (changes once a day)."""
    who = cfg.get("your_name", "the user")
    return f"{tune.text('chat', 'plain_prompt').replace('{who}', who)}\n\nToday is {now:%A %d %b %Y}.", []


def notes_context(cfg, now, tune):
    """The notes folder only: each note's text (most recently edited first, within INDEX_BUDGET chars, shared
    out evenly), plus keyword retrieval over all of it per question."""
    docs_dir = cfg_path(cfg, "docs_dir", "~/Desktop/Notes")
    docs = read_docs(docs_dir)
    who = cfg.get("your_name", "the user")
    lines = [tune.text("chat", "notes_prompt").replace("{who}", who), "",
             f"{NOTES_MARK} files in {docs_dir}, most recently edited first ==="]
    share = INDEX_BUDGET // max(1, len(docs))
    for p, mtime, text in docs:
        body = annotate_dates(text, mtime)
        cut = body[:share].rstrip() + (" …(more in the file; ask about it)" if len(body) > share else "")
        lines += [f"--- {p.name} (edited {mtime:%a %d %b}) ---", cut, ""]
    if not docs:
        lines += ["(none: the folder is empty or has no readable files)", ""]
    lines += ["=== STATUS ===", *week_header(now)]
    return "\n".join(lines), note_corpus(docs)


def context_for(mode, cfg, now, tune):
    if mode == "agent":  # the phone agent has its own instructions and tools
        return "", []
    return {"plain": plain_context, "notes": notes_context, "all": assistant_context}[mode](cfg, now, tune)


def assistant_context(cfg, now, tune):
    """(system prompt, retrieval corpus) for context "all" (mail and notes).

    Ordered so that during a day the prompt only grows at the end, which lets llama-server reuse its cache
    (see warm_cache): fixed instructions, this week's brief, every email oldest first (new mail is appended),
    notes, then a short status block with the date and counts. The window start and the per-mailbox length
    cap move only at midnight, so new mail never changes earlier lines."""
    mon, _ = week_of(now)
    today = now.replace(hour=0, minute=0, second=0, microsecond=0)
    since = min(today - dt.timedelta(days=7), mon)
    msgs = sorted((m for m in load_cache().values() if msg_time(m) >= since), key=msg_time, reverse=True)
    docs = read_docs(cfg_path(cfg, "docs_dir", "~/Desktop/Notes"))
    note = note_path(cfg_path(cfg, "notes_dir", "~/Desktop/Headlines"), now)
    errors = json.loads(ERRORS.read_text()) if ERRORS.exists() else []

    lines = [tune.text("chat").replace("{who}", cfg.get("your_name", "the user")), "",
             "=== THIS WEEK'S BRIEF (you wrote it at the last refresh) ===",
             note.read_text().strip() if note.exists() else "(not written yet)", "",
             f"{EMAILS_MARK} every email since {since:%a %d %b}, one line each, oldest first, mailbox in brackets ==="]
    groups = dict(by_mailbox(msgs, cfg))
    names = [s.get("name", "?") for s in cfg.get("source", [])] + [n for n in groups if n not in
                                                                   [s.get("name") for s in cfg.get("source", [])]]
    share = INDEX_BUDGET // max(1, len(names))
    shown, status = [], []
    for name in names:
        ms = groups.get(name, [])  # newest first
        keep = [m for m in ms if msg_time(m) >= today]  # today's mail is always listed (it is appended)
        used = 0
        for m in (m for m in ms if msg_time(m) < today):  # older mail fills this mailbox's share
            entry = email_entry(m, body=False)
            if used + len(entry) > share:
                break
            keep.append(m)
            used += len(entry)
        shown += keep
        problem = next((e for e in errors if e.startswith(f"{name}:")), "")
        hidden = len(ms) - len(keep)
        status.append(f"- {name}: {len(ms)} emails ({sum(m['bulk'] for m in ms)} newsletters)"
                      + (f"; {hidden} older ones not listed (ask about them by name or topic)" if hidden else "")
                      + (f". Last fetch failed ({problem.split(':', 1)[1].strip()}), so this may be out of date" if problem else ""))
    lines += [f"- [{m['source']}] {email_entry(m, body=False)[2:]}" for m in sorted(shown, key=msg_time)] or ["(none)"]
    lines += ["", f"{NOTES_MARK} files in {cfg_path(cfg, 'docs_dir', '~/Desktop/Notes')} ==="]
    lines += [f"- {p.name} (edited {mtime:%a %d %b}): {text[:150].replace(chr(10), ' ')}…" for p, mtime, text in docs] or ["(none)"]
    lines += ["", "=== STATUS ===", *week_header(now), "Mailboxes:", *status]

    corpus = [{"kind": "email", "box": m["source"], "msg": m,
               "head": f"{m['source']} {m['from']} {m['subject']} {msg_time(m):%a %d %b}".lower(),
               "body": annotate_dates(m["body"], msg_time(m)).lower()} for m in msgs]
    return "\n".join(lines), corpus + note_corpus(docs)


def retrieve(question, corpus, now, cfg, mode="all"):
    """Pick the emails and note passages most relevant to the question (keyword scoring, no extra model)."""
    q = question.lower()
    terms = {w for w in re.findall(r"[a-z0-9@._-]{3,}", q) if w not in STOPWORDS}
    for word in re.findall(r"\b(today|tonight|tomorrow|" + "|".join(WEEKDAYS) + r")\b", q):
        terms.add(annotate_dates(word, now).split("(")[1].rstrip(")")[4:].lower())  # e.g. "09 dec"
    boxes = {s["name"].lower() for s in cfg.get("source", []) if s.get("name", "").lower() in q}
    terms -= boxes  # a mailbox name filters, it shouldn't score
    for t in list(terms):
        terms.update(SYNONYMS.get(t, ()))
    scored = []
    for item in corpus:
        if boxes and item["kind"] == "email" and item["box"].lower() not in boxes:
            continue  # "anything from NCBS?" -> only NCBS
        score = sum(3 * item["head"].count(t) + item["body"].count(t) for t in terms)
        if score:
            scored.append((score, item))
    scored.sort(key=lambda x: -x[0])
    emails = [it for _, it in scored if it["kind"] == "email"][:TOP_EMAILS]
    notes = [it for _, it in scored if it["kind"] == "note"][:TOP_NOTES]
    if not emails:  # general question: newest personal emails
        emails = [it for it in corpus if it["kind"] == "email" and not it["msg"]["bulk"]
                  and (not boxes or it["box"].lower() in boxes)][:4]
    head = "Relevant notes for this question:" if mode == "notes" else "Relevant emails and notes for this question:"
    out = [head]
    out += [f"[{it['box']}] {email_entry(it['msg'])[2:]}" for it in emails]
    out += [f"[note: {it['name']}] {it['text']}" for it in notes]
    return "\n".join(out) if len(out) > 1 else f"{head} none found."


def text_of(content):
    if isinstance(content, list):
        return "\n".join(part.get("text", "") for part in content if isinstance(part, dict))
    return str(content or "")


def with_context(messages, system, corpus, cfg, attached=None, mode="all"):
    """Our system prompt first; retrieved mail/notes attached to the latest question (none in "plain" mode).

    `attached` remembers what was sent for each question. Earlier questions in a conversation are resent
    exactly as the model first read them, so the conversation so far stays a prefix of llama-server's cache
    and a follow-up only costs its own tokens (otherwise everything after the system prompt is re-read)."""
    attached = {} if attached is None else attached
    msgs = [dict(m) for m in messages]
    extra = text_of(msgs.pop(0)["content"]) if msgs and msgs[0].get("role") == "system" else ""
    users = [i for i, m in enumerate(msgs) if m.get("role") == "user"]
    for i in users:
        q = text_of(msgs[i]["content"])
        if i == users[-1] and mode != "plain":
            now = now_local()
            attached.pop(q, None)
            attached[q] = f"{retrieve(q, corpus, now, cfg, mode)}\n\n(Now: {now:%a %d %b %H:%M})\nQuestion: {q}"
            while len(attached) > 500:
                attached.pop(next(iter(attached)))
        if q in attached:
            msgs[i] = dict(msgs[i], content=attached[q])
    sysmsg = system + (f"\n\nExtra instructions from the user:\n{extra}" if extra.strip() else "")
    return [{"role": "system", "content": sysmsg}] + msgs



class Assistant:
    """Holds the assistant context and rebuilds it when what it uses (mail, notes, the weekly note, the date)
    changes. mode: "plain" (no mail or notes), "notes" or "all" (see MODES)."""

    def __init__(self, cfg, tune, mode="all"):
        self.cfg, self.tune, self.sig, self.lock, self.warming = cfg, tune, None, threading.Lock(), None
        self.mode = check_mode(mode)
        self.cancel = threading.Event()  # set to stop the current warm_cache
        self.attached = {}  # question -> text sent for it (see with_context)
        self.prep, self.prep_error, self.prep_log = None, None, []

    def start(self, proc, fetch, quiet=False):
        """In the background: fetch mail while the model loads, then prepare the context. Questions wait
        for this (wait_started), so `brief chat` can take your question while it runs."""
        def run():
            _log_buffer.lines = self.prep_log if quiet else None
            try:
                if fetch:
                    fetch_quietly(self.cfg)
                llm.wait_for_server(proc)
                self.get()
            except BaseException as e:
                self.prep_error = e
            finally:
                _log_buffer.lines = None
        fetch = fetch and self.mode == "all"
        self.prep_what = "fetching mail and loading the model" if fetch else "loading the model"
        self.prep = threading.Thread(target=run, daemon=True)
        self.prep.start()

    def wait_started(self, say=lambda msg: None):
        if self.prep and self.prep.is_alive():
            say(f"(still {self.prep_what}...)")
            self.prep.join()
        for line in self.prep_log:
            log(line)
        self.prep_log.clear()
        if self.prep_error:
            e, self.prep_error = self.prep_error, None
            raise e

    def invalidate(self):
        """The model restarted with an empty cache: prepare the context again."""
        with self.lock:
            self.sig = None

    def set_mode(self, mode):
        """Switch what the assistant sees; the next question uses the new context. Stops reading the old
        context into the model (that can take minutes), so the model is free at once."""
        with self.lock:
            self.mode, self.sig = check_mode(mode), None
            self.attached.clear()
            self.cancel.set()

    def signature(self):
        if self.mode in ("plain", "agent"):
            return self.mode, now_local().date(), ()
        docs_dir = cfg_path(self.cfg, "docs_dir", "~/Desktop/Notes")
        files = [] if self.mode == "notes" else [
            CACHE, ERRORS, note_path(cfg_path(self.cfg, "notes_dir", "~/Desktop/Headlines"), now_local())]
        files += sorted(docs_dir.rglob("*")) if docs_dir.is_dir() else []
        return self.mode, now_local().date(), tuple((str(f), f.stat().st_mtime) for f in files if f.exists())

    def get(self):
        with self.lock:
            sig = self.signature()
            if sig != self.sig:
                self.system, self.corpus = context_for(self.mode, self.cfg, now_local(), self.tune)
                self.sig = sig
                self.cancel.set()  # an older context still being read in is out of date
                self.cancel = threading.Event()
                if self.mode not in ("plain", "agent"):  # plain: a few hundred tokens, not worth a saved cache
                    self.warming = threading.Thread(target=warm_cache, args=(self.tune, self.system, self.cancel),
                                                    daemon=True)
                    self.warming.start()
                else:
                    self.warming = None
            return self.system, self.corpus

    def ready(self, say=lambda msg: None):
        """Wait for the cache update to finish, so a question reuses it instead of racing it."""
        if self.warming and self.warming.is_alive():
            say("(reading the assistant's context into the model first...)")
            self.warming.join()


_warm_lock = threading.Lock()


def prompt_stages(tune, system):
    """The chat-template text of the system turn, cut at the start of the email list, at the notes,
    and at its end (plus the user-turn header): each a prefix of the next. Works with any chat template."""
    full = llm.template_prefix(tune, system)
    start = full.index(system)
    cuts = [system.find(mark) for mark in (EMAILS_MARK, NOTES_MARK)]
    return [full[:start + c] for c in cuts if c > 0] + [full]


def warm_cache(tune, system, cancel=None):
    """Put the assistant's system prompt in llama-server's cache and save it to disk; later starts restore
    it in a second instead of re-reading all the mail (minutes on this CPU).

    Hybrid models (Qwen3.5, LFM2) can only resume from cache checkpoints, which llama-server makes just
    before the end of each request. So the prompt is fed in stages (to the email list, to the notes, to the
    end) to leave a checkpoint at each boundary, starting from the last saved cache: new mail, which is
    appended to the email list, then costs only the new lines instead of the whole prompt.

    cancel: a threading.Event; when set (e.g. /context switched away), stop at once and save nothing."""
    try:
        _warm_cache(tune, system, cancel or threading.Event())
    except llm.Cancelled:
        pass


def _warm_cache(tune, system, cancel):
    # the saved cache only fits the model and launch flags it was made with
    name = hashlib.sha1((tune.launch_hash() + system).encode()).hexdigest()[:16] + ".bin"
    SLOTS.mkdir(parents=True, exist_ok=True)
    # One llama-server can be shared by several `brief` processes (nightly refresh, chat). Without a
    # lock across them, one's restore wipes the other's half-built cache and both start over.
    with _warm_lock, open(SLOTS / ".lock", "a") as held:
        try:
            fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            log("another brief process is preparing the assistant; waiting for it...")
            while True:
                try:
                    fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    break
                except BlockingIOError:
                    if cancel.wait(1):
                        raise llm.Cancelled() from None
        if (SLOTS / name).exists():  # possibly just saved by that other process
            try:
                phone.slot_needed(tune, SLOTS / name)  # phone backend: make sure the phone has it
                llm.llm_post(tune, "/slots/0?action=restore", {"filename": name})
                log("assistant ready (cached context restored)")
                return
            except Exception as e:
                log(f"cache restore failed ({e}); rebuilding")
        t0 = time.time()
        meta = SLOTS / ".models.json"  # slot file -> launch hash, so we never restore another model's cache
        try:
            owners = json.loads(meta.read_text())
        except (OSError, ValueError):
            owners = {}
        previous = [f for f in sorted(SLOTS.glob("*.bin"), key=lambda f: f.stat().st_mtime)
                    if owners.get(f.name) == tune.launch_hash()]
        if previous:  # the last context: everything up to the first change is reused
            try:
                phone.slot_needed(tune, previous[-1])
                llm.llm_post(tune, "/slots/0?action=restore", {"filename": previous[-1].name})
            except Exception as e:
                log(f"previous cache not restored ({e})")
        log(f"reading the assistant's context into the model (~{len(system) // 4} tokens; unchanged parts are reused)...")
        reread = 0
        for prefix in prompt_stages(tune, system):
            reread += llm.warm_prefix(tune, prefix, cancel)  # raises Cancelled: nothing is saved
        llm.llm_post(tune, "/slots/0?action=save", {"filename": name})
        phone.slot_pulled(tune, SLOTS / name)  # phone backend: keep the local mirror these checks use
        owners[name] = tune.launch_hash()
        for old in sorted(SLOTS.glob("*.bin"), key=lambda f: f.stat().st_mtime)[:-2]:
            old.unlink()  # keep the 2 newest (~240 MB each)
            phone.slot_removed(tune, old.name)
            owners.pop(old.name, None)
        meta.write_text(json.dumps(owners))
        log(f"assistant ready ({time.time() - t0:.0f}s, read {reread} new tokens)")
