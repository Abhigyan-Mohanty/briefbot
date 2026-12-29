"""Gathering: mail (IMAP, Gmail web, other webmail), the local mail cache, and your notes folder.
Unchanged from the single-file briefer apart from the imports."""
import datetime as dt
import email
import email.policy
import html
import imaplib
import json
import os
import re
import subprocess
import time
import urllib.parse
import zipfile
from email.utils import parsedate_to_datetime

from .common import (BODY_CHARS, BULK_SENDER, CACHE, CACHE_DIR, DOC_CHARS, ERRORS, GMAIL_PAGES, KEEP_DAYS,
                     MAX_MESSAGES, MONTHS, PROFILES, WEEKDAYS, LoginNeeded, log, make_msg, msg_time, now_local,
                     window_start)

# ---------------------------------------------------------------- credentials

KEYRING = "loc-briefer"


def keyring_get(key):
    try:
        import keyring
        return keyring.get_password(KEYRING, key)
    except Exception:
        return None


def credentials(src):
    """(user, password) for a source: config.toml first, then your GNOME keyring (`brief login NAME`)."""
    name = src.get("name", "?")
    user = src.get("user", "")
    if not user or user.startswith("you@"):
        user = keyring_get(f"{name}:user") or ""
    pw = src.get("password", "")
    if src.get("password_cmd"):
        pw = subprocess.run(src["password_cmd"], shell=True, capture_output=True, text=True, check=True).stdout.strip()
    return user, pw or keyring_get(name) or ""


# ---------------------------------------------------------------- IMAP

def to_text(part):
    try:
        text = part.get_content()
    except Exception:
        return ""
    if part.get_content_type() == "text/html":
        text = re.sub(r"(?is)<(script|style|head)\b.*?</\1>", " ", text)
        text = re.sub(r"(?i)<br\s*/?>|</(p|div|tr|li)>", "\n", text)
        text = html.unescape(re.sub(r"<[^>]+>", " ", text))
    kept = []
    for line in text.splitlines():
        if line.strip().startswith("-----Original Message") or re.match(r"\s*On .{5,200} wrote:\s*$", line):
            break  # everything below is the quoted thread
        if not line.lstrip().startswith(">"):
            kept.append(line)
    text = re.sub(r"https?://\S+", "[link]", "\n".join(kept))
    return re.sub(r"\s+", " ", text).strip()


def parse_imap(raw, source):
    m = email.message_from_bytes(raw, policy=email.policy.default)
    try:
        date = parsedate_to_datetime(m["Date"]).astimezone()
    except Exception:
        date = None
    sender = str(m.get("From", ""))
    bulk = (bool(m["List-Unsubscribe"]) or bool(BULK_SENDER.search(sender))
            or str(m.get("Precedence", "")).lower() in ("bulk", "list", "junk"))
    body = ""
    if not bulk:
        try:
            part = m.get_body(preferencelist=("plain", "html"))
        except Exception:
            part = None
        body = to_text(part)[:BODY_CHARS] if part else ""
    return make_msg(source, sender, str(m.get("Subject", "")), date, bulk, body, str(m.get("Message-ID", "")))


def fetch_imap(src, since):
    """Read-only IMAP fetch. Returns None if the source isn't configured yet."""
    name = src["name"]
    user, pw = credentials(src)
    if not user or not pw:
        raise LoginNeeded("no username/password saved")
    for attempt in range(3):  # wifi may still be reconnecting right after wake-up
        try:
            imap = imaplib.IMAP4_SSL(src["host"], src.get("port", 993), timeout=60)
            break
        except OSError:
            if attempt == 2:
                raise
            time.sleep(20)
    msgs = []
    try:
        imap.login(user, pw)
        day = since - dt.timedelta(days=1)  # SINCE is date-only, in the server's timezone
        crit = f"{day.day:02d}-{MONTHS[day.month - 1]}-{day.year}"
        for folder in src.get("folders", ["INBOX"]):
            if imap.select(f'"{folder}"', readonly=True)[0] != "OK":  # readonly: nothing marked read
                log(f"{name}: cannot open folder {folder}")
                continue
            ids = imap.search(None, "SINCE", crit)[1][0].split()[-MAX_MESSAGES:]
            if ids:
                _, data = imap.fetch(b",".join(ids), "(BODY.PEEK[]<0.65536>)")
                for item in data:
                    if isinstance(item, tuple):
                        try:
                            msgs.append(parse_imap(item[1], name))
                        except Exception as e:
                            log(f"{name}: skipped unparsable message ({e})")
    finally:
        try:
            imap.logout()
        except Exception:
            pass
    return msgs


# ---------------------------------------------------------------- web scraping

ROUNDCUBE = {  # default selectors for `type = "webmail"`; override any in config.toml
    "row": "#messagelist tbody tr",
    "from": ".fromto .adr, .from .adr, td.fromto, td.from",
    "subject": ".subject a span, .subject a, td.subject",
    "date": ".date",
    "snippet": "",
    "login_selector": "#rcmloginuser, input[type=password]",
    "user_field": "#rcmloginuser, input[name=_user], input[type=email], input[name*=user i]",
    "pass_field": "#rcmloginpwd, input[name=_pass], input[type=password]",
    "list": "#messagelist",   # present (even if empty) once the inbox has loaded
}

ROWS_JS = """(s) => [...document.querySelectorAll(s.row)].filter(r => r.offsetParent !== null).map(r => {
  const q = k => {  // try each comma-separated selector in priority order
    for (const sel of (s[k] || '').split(',').map(x => x.trim()).filter(Boolean)) {
      const el = r.querySelector(sel); if (el) return el;
    }
    return null;
  };
  const txt = el => (el ? el.textContent.trim() : '');
  const f = q('from'), d = q('date'), t = f && (f.matches('[title]') ? f : f.querySelector('[title]'));
  return {name: f ? (f.getAttribute('name') || txt(f)) : '',
          email: f ? (f.getAttribute('email') || (t ? t.getAttribute('title') : '') || '') : '',
          subject: txt(q('subject')), snippet: txt(q('snippet')).replace(/^-\\s*/, ''),
          date: d ? (d.getAttribute('title') || txt(d)) : '',
          id: (q('id') && q('id').getAttribute(s.id_attr)) || ''};
})"""

GMAIL = {"row": "div[role=main] tr.zA", "from": ".yW [email]", "subject": ".bog", "snippet": ".y2",
         "date": ".xW [title]", "id": "[data-legacy-last-message-id]", "id_attr": "data-legacy-last-message-id"}


def parse_web_date(text, now):
    t = re.sub(r"\(.*?\)", "", text).replace(" ", " ").replace("\xa0", " ").replace(",", " ")
    t = " ".join(t.split())
    for fmt in ("%a %b %d %Y %I:%M %p", "%a %d %b %Y %H:%M", "%a %d %b %Y %I:%M %p", "%a %b %d %Y %H:%M",
                "%Y-%m-%d %H:%M", "%d.%m.%Y %H:%M", "%d/%m/%Y %H:%M", "%b %d %Y %I:%M %p"):
        try:
            return dt.datetime.strptime(t, fmt).astimezone()
        except ValueError:
            pass
    m = re.match(r"(today|yesterday|mon|tue|wed|thu|fri|sat|sun)\w*\s+(\d{1,2}):(\d{2})\s*(am|pm)?", t, re.I)
    if m:  # Roundcube-style "Today 18:53", "Mon 09:10"
        word, h, mi = m.group(1).lower(), int(m.group(2)), int(m.group(3))
        if m.group(4):
            h = h % 12 + (12 if m.group(4).lower() == "pm" else 0)
        if word == "today":
            d = now.date()
        elif word == "yesterday":
            d = now.date() - dt.timedelta(days=1)
        else:
            d = now.date() - dt.timedelta(days=(now.weekday() - [w[:3] for w in WEEKDAYS].index(word)) % 7)
        return dt.datetime.combine(d, dt.time(h, mi)).astimezone()
    return None


def rows_to_msgs(source, rows, now):
    msgs = []
    for r in rows:
        name, addr = r["name"].strip(), r["email"].strip()
        sender = f"{name} <{addr}>" if addr and addr != name else (name or addr)
        msgs.append(make_msg(source, sender, r["subject"].strip(), parse_web_date(r["date"], now),
                             bool(BULK_SENDER.search(addr or name)), r["snippet"].strip()[:BODY_CHARS], r["id"]))
    return msgs


def open_browser(p, profile, headless=True):
    exe = p.chromium.executable_path
    ver = subprocess.run([exe, "--version"], capture_output=True, text=True).stdout.split()[-1]
    return p.chromium.launch_persistent_context(
        str(profile), channel="chromium", headless=headless,
        user_agent=f"Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{ver} Safari/537.36",
        args=["--disable-blink-features=AutomationControlled"], ignore_default_args=["--enable-automation"],
        viewport={"width": 1400, "height": 1000})


def lean(ctx):
    """Skip images, media and fonts: the scraper only needs text, and pages load much faster."""
    ctx.route("**/*", lambda route: route.abort() if route.request.resource_type in ("image", "media", "font")
              else route.continue_())
    return ctx


def wait_for(page, ready_sel, login_check, timeout=45):
    for _ in range(timeout * 2):
        if login_check(page):
            raise LoginNeeded
        if page.query_selector(ready_sel):
            return
        page.wait_for_timeout(500)
    raise RuntimeError("mailbox page didn't load (not signed in, or the page layout changed)")


def scrape_gmail(src, since, now):
    """Reads the inbox list (sender, subject, preview line, date) without opening any
    message, so nothing gets marked as read."""
    from playwright.sync_api import sync_playwright
    profile = PROFILES / src["name"]
    if not profile.exists():
        raise LoginNeeded
    query = f"in:inbox after:{since - dt.timedelta(days=1):%Y/%m/%d}"
    rows = []
    with sync_playwright() as p:
        ctx = lean(open_browser(p, profile))
        try:
            page = ctx.pages[0] if ctx.pages else ctx.new_page()
            page.goto("https://mail.google.com/mail/u/0/#search/" + urllib.parse.quote_plus(query),
                      wait_until="domcontentloaded", timeout=60_000)
            wait_for(page, f"{GMAIL['row']}, div[role=main] td.TC",
                     lambda pg: urllib.parse.urlparse(pg.url).hostname != "mail.google.com")
            for _ in range(GMAIL_PAGES):
                batch = page.evaluate(ROWS_JS, GMAIL)
                rows += batch
                older = page.locator('div[role=button][aria-label="Older"]:visible')
                if not batch or older.count() == 0 or older.first.get_attribute("aria-disabled") == "true":
                    break
                first = batch[0]["id"] or batch[0]["subject"]
                older.first.click()
                for _ in range(30):  # wait for the next page to replace the rows
                    page.wait_for_timeout(500)
                    nxt = page.evaluate(ROWS_JS, GMAIL)
                    if nxt and (nxt[0]["id"] or nxt[0]["subject"]) != first:
                        break
        finally:
            ctx.close()
    return rows_to_msgs(src["name"], rows, now)


def scrape_webmail(src, since, now):
    """Generic webmail list scraper; defaults fit Roundcube (common for custom-domain mail).
    Signs in with the saved username/password whenever the login form shows up, because
    Roundcube-style sessions expire within minutes and can't be kept in a browser profile."""
    from playwright.sync_api import sync_playwright
    sel = {**ROUNDCUBE, **{k: v for k, v in src.items() if k in ROUNDCUBE}}
    first = lambda pg, css: next((pg.locator(c.strip()).first for c in css.split(",")
                                  if pg.query_selector(c.strip())), None)

    def state(pg, timeout=30):
        """'list' once the inbox shows, 'login' if the sign-in form is showing."""
        for i in range(timeout * 2):
            if pg.query_selector(sel["row"]):
                return "list"
            field = first(pg, sel["login_selector"])
            if field is not None and field.is_visible():
                return "login"
            if i > 10 and sel.get("list") and pg.query_selector(sel["list"]):
                return "list"  # inbox loaded but empty
            pg.wait_for_timeout(500)
        raise RuntimeError("mailbox page didn't load (the page layout may differ: set row/list selectors)")

    PROFILES.mkdir(mode=0o700, exist_ok=True)
    with sync_playwright() as p:
        ctx = lean(open_browser(p, PROFILES / src["name"]))
        try:
            page = ctx.pages[0] if ctx.pages else ctx.new_page()
            page.goto(src["url"], wait_until="domcontentloaded", timeout=60_000)
            if state(page) == "login":
                user, pw = credentials(src)
                if not user or not pw:
                    raise LoginNeeded("no username/password saved")
                first(page, sel["user_field"]).fill(user)
                pw_field = first(page, sel["pass_field"])
                pw_field.fill(pw)
                with page.expect_navigation(wait_until="domcontentloaded", timeout=60_000):
                    pw_field.press("Enter")
                if state(page) == "login":
                    raise LoginNeeded("sign-in was rejected (wrong username or password?)")
            page.wait_for_timeout(1500)  # let the list finish rendering
            rows = page.evaluate(ROWS_JS, sel)
        finally:
            ctx.close()
    return rows_to_msgs(src["name"], rows, now)


# ---------------------------------------------------------------- gathering

def load_cache():
    return json.loads(CACHE.read_text()) if CACHE.exists() else {}


def save_cache(cache, now):
    cutoff = now - dt.timedelta(days=KEEP_DAYS)
    cache = {k: m for k, m in cache.items() if msg_time(m) >= cutoff}
    CACHE_DIR.mkdir(exist_ok=True)
    CACHE.write_text(json.dumps(cache))
    os.chmod(CACHE, 0o600)


def fetch_all(cfg, since, now):
    """Fetch every source into the cache. A failing source keeps its cached mail."""
    cache, errors = load_cache(), []
    for src in cfg.get("source", []):
        name, kind = src.get("name", "?"), src.get("type", "imap")
        try:
            if kind == "imap":
                msgs = fetch_imap(src, since)
            elif kind == "gmail-web":
                msgs = scrape_gmail(src, since, now)
            elif kind == "webmail":
                msgs = scrape_webmail(src, since, now)
            else:
                raise ValueError(f"unknown type {kind!r}")
        except LoginNeeded as e:
            errors.append(f"{name}: {e or 'not signed in'}. Run `brief login {name}`")
            continue
        except Exception as e:
            errors.append(f"{name}: {type(e).__name__}: {str(e).splitlines()[0] if str(e) else ''}")
            continue
        if msgs is None:
            continue
        for m in msgs:
            m["seen"] = cache.get(m["key"], {}).get("seen", now.isoformat())
            cache[m["key"]] = m
        log(f"{name}: {len(msgs)} messages")
    for e in errors:
        log(e)
    save_cache(cache, now)
    ERRORS.write_text(json.dumps(errors))
    return sorted((m for m in cache.values() if msg_time(m) >= since), key=msg_time, reverse=True), errors


def doc_text(p):
    ext = p.suffix.lower()
    if ext in (".md", ".txt", ".markdown", ".org", ".rst", ".csv"):
        return p.read_text(errors="replace")
    if ext == ".pdf":
        return subprocess.run(["pdftotext", "-l", "20", str(p), "-"], capture_output=True, text=True,
                              timeout=60).stdout
    if ext in (".docx", ".odt"):
        with zipfile.ZipFile(p) as z:
            xml = z.read("word/document.xml" if ext == ".docx" else "content.xml").decode("utf-8", "replace")
        return html.unescape(re.sub(r"<[^>]+>", "", re.sub(r"</(w:p|text:p|text:h)>", "\n", xml)))
    return None


def read_docs(docs_dir):
    """Documents in the notes folder, most recently edited first."""
    if not docs_dir.is_dir():
        return []
    files = [p for p in docs_dir.rglob("*") if p.is_file()
             and not any(part.startswith(".") for part in p.relative_to(docs_dir).parts)]
    docs = []
    for p in sorted(files, key=lambda p: p.stat().st_mtime, reverse=True):
        try:
            text = doc_text(p)
        except Exception as e:
            log(f"notes: cannot read {p.name}: {e}")
            continue
        if text is None:
            log(f"notes: skipping {p.name} (unsupported type)")
            continue
        text = re.sub(r"\n\s*\n+", "\n\n", re.sub(r"[ \t]+", " ", text)).strip()
        if text:
            docs.append((p, dt.datetime.fromtimestamp(p.stat().st_mtime).astimezone(), text[:DOC_CHARS]))
    return docs


def demo_messages(now):
    ago = lambda h: now - dt.timedelta(hours=h)
    return [dict(m, seen=now.isoformat()) for m in [
        make_msg("Work", "Meera <meera@work.example>", "Design review prep", ago(1), False,
                 "Can you send me the onboarding metrics deck before the 4pm design review today?"),
        make_msg("Gmail", "Rahul (Acme Corp) <rahul@acme.example>", "Contract redlines", ago(3), False,
                 "Attached are our redlines. Need your sign-off by Wednesday EOD so legal can file."),
        make_msg("Work", "HR <hr@work.example>", "FW: Offsite dates", ago(5), False,
                 "Offsite is confirmed for Dec 18-19 in Goa. Please book travel by Friday."),
        make_msg("Gmail", "Priya <priya@mail.example>", "Lunch tomorrow?", ago(6), False,
                 "Are we still on for lunch tomorrow at 1pm at Cafe Mocha?"),
        make_msg("Gmail", "noreply@bank.example", "Your November statement is ready", ago(8), True, ""),
        make_msg("Gmail", "TechWeekly <newsletter@techweekly.example>", "This week in AI", ago(10), True, ""),
    ]]


def fetch_quietly(cfg):
    now = now_local()
    if cfg.get("source"):
        log("fetching mail (skip with --no-fetch)...")
        fetch_all(cfg, window_start(now), now)
