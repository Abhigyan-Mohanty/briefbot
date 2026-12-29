"""briefbot: a private weekly brief built from your mail and notes, by a local LLM (CLI only).

Every night at 00:00 (and whenever you run `brief refresh`) it gathers this week's mail plus the documents
in ~/Desktop/Notes, digests each new email once (cached), and rewrites this week's note in ~/Desktop/Headlines/.

commands:
  brief refresh [--demo] [--out DIR]   rebuild this week's note now (what the nightly job runs)
  brief ask "QUESTION"                 one-shot question to your assistant
  brief chat                           interactive assistant (/context /reset /refresh /set k=v /stats /config /quit)
      --context plain|notes|all|agent  plain = just the model (default) · notes · all = mail + notes · agent = phone agent
  brief agent ["REQUEST"]              the phone agent: check or do things on the phone (no request = interactive)
      --status | --log [N] | --keys | --add-key NAME [--tools guest|all|a,b] | --remove-key NAME
  brief digest [--rebuild] [--export F]  run the map stage only: show digest cache hits / misses
  brief bench [--dry-run]              llama-bench sweep (models x threads x ubatch) -> table
  brief eval [init --n 40]             score the digest stage on hand-checked emails in eval/cases/
  brief config show|edit|cmd           resolved tune.toml + exact llama-server command line
  brief fetch                          fetch from all mail sources and list results (no LLM)
  brief login NAME                     sign in to a mail source (browser window, or username/password)
  brief status | open | logs           sources and timer | open this week's note | nightly-run logs
  brief enable | disable               turn the nightly 00:00 refresh on or off

LLM commands take --profile NAME, --set section.key=value (repeatable) and --stats panel|plain|off.
"""
import argparse
import fcntl
import json
import os
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path

from . import agent as agentmod
from . import assistant as asst
from . import llm, pipeline, tune as tunemod
from .common import (CACHE_DIR, CONFIG, DIGESTS, ERRORS, KEEP_DAYS, PROFILES, ROOT, RUNS, TUNE, UNIT, cfg_path,
                     load_config, log, msg_time, note_path, notify, now_local, week_of, window_start)
from .fetch import (KEYRING, credentials, demo_messages, fetch_all, fetch_imap, load_cache, read_docs, save_cache,
                    scrape_webmail)
from .stats import Live, PowerProfile, on_battery, record_run


class Backend:
    """Starts the model only when a stage actually needs it (a night with no new mail may not), switches the
    power profile for the duration, and stops the model again afterwards if we started it."""

    def __init__(self, tune, live=None):
        self.tune, self.live, self.proc, self.power, self.started = tune, live, None, None, False

    def ensure(self):
        if self.started:
            if not llm.server_up(self.tune):  # e.g. another brief process stopped the one we were sharing
                self.proc = llm.start_server(self.tune)
            return
        if self.tune["runtime"]["fail_if_on_battery"] and on_battery():
            raise RuntimeError("on battery and fail_if_on_battery = true in tune.toml")
        if not llm.remote(self.tune):  # a remote model doesn't use this machine's CPU
            self.power = PowerProfile(self.tune["runtime"]["power_profile"]).__enter__()
            if self.live:
                self.live.power = self.power.current()
        log(f"{'checking the remote' if llm.remote(self.tune) else 'loading'} {self.tune.model_name()}...")
        self.proc = llm.start_server(self.tune)
        self.started = True

    def restart(self, tune):
        """New launch settings (e.g. /set server.threads=3 in chat)."""
        llm.stop_server(self.proc)
        self.tune, self.started, self.proc = tune, True, llm.start_server(tune)

    def close(self):
        llm.stop_server(self.proc)
        self.proc = None
        if self.power:
            self.power.__exit__(None, None, None)
            self.power = None

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()


def load_tune(args, extra_sets=()):
    return tunemod.load(getattr(args, "profile", None), list(getattr(args, "set", None) or []) + list(extra_sets))


def stop_on_signals():
    """Closing the terminal or `kill` exits through our cleanup, which stops the model and restores power."""
    for sig in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, lambda *_: sys.exit(1))


# ---------------------------------------------------------------- refresh

def write_note(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(f".{path.name}.tmp")
    tmp.write_text(text, encoding="utf-8")
    os.replace(tmp, path)  # atomic: the note is never half-written


def cmd_refresh(args):
    stop_on_signals()
    CACHE_DIR.mkdir(exist_ok=True)
    lock = open(CACHE_DIR / "lock", "w")
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)  # nightly job vs. manual run
    except BlockingIOError:
        sys.exit("A refresh is already running.")
    tune = load_tune(args)
    t0, now, cfg = time.time(), now_local(), load_config()
    mon, sun = week_of(now)
    since = window_start(now)
    notes_dir = args.out or cfg_path(cfg, "notes_dir", "~/Desktop/Headlines")
    docs = read_docs(cfg_path(cfg, "docs_dir", "~/Desktop/Notes"))

    if args.demo:
        msgs, errors = demo_messages(now), []
    elif not cfg.get("source") and not docs:
        sys.exit(f"Nothing to brief: no mail sources in {CONFIG} and no documents in the notes folder.")
    else:
        msgs, errors = fetch_all(cfg, since, now)
    n_bulk = sum(m["bulk"] for m in msgs)
    log(f"{len(msgs)} emails ({n_bulk} newsletters) since {since:%a %d %b}, {len(docs)} notes")

    live = Live(tune, args.stats)
    stats = {}
    with Backend(tune, live) as backend:
        try:
            if msgs or docs:
                brief, stats = pipeline.build_brief(tune, msgs, docs, now, cfg, backend, live,
                                                    use_cache=not args.demo)
            else:
                brief = "_No mail or notes yet this week._"
        except Exception as e:  # keep the previous note rather than replacing it with nothing
            live.close()
            notify(f"Weekly note refresh failed: {e}")
            record_run("refresh", tune, live, {"error": str(e)})
            sys.exit(f"LLM step failed, note left unchanged: {e}")
        live.close()

        secs = int(time.time() - t0)
        year, week, _ = now.isocalendar()
        meta = (f"Refreshed {now:%a %d %b %H:%M} · {len(msgs)} emails ({n_bulk} newsletters) · "
                f"{len(docs)} notes · took {secs // 60}m {secs % 60}s")
        if stats:
            meta += (f" · digested {stats['digested']} new, {stats['cached']} cached · {tune.model_name()}"
                     + (f" · {stats['failed']} digests failed" if stats["failed"] else "")
                     + (f" · {stats['flagged']} items flagged ⚠" if stats["flagged"] else ""))
        warn = "".join(f"> ⚠ {e}\n" for e in errors)
        text = (f"# Headlines: Week {week}, {year}{' (demo)' if args.demo else ''}\n"
                f"_{mon:%a %d %b} - {sun:%a %d %b %Y}_  \n_{meta}_\n\n{warn}{warn and chr(10)}{brief}\n")
        path = note_path(notes_dir, now)
        write_note(path, text)
        if errors:
            notify("; ".join(errors))
        print(brief)
        log(f"wrote {path}")
        for line in live.summary():
            log(line)
        record_run("refresh", tune, live, {"emails": len(msgs), "notes": len(docs), **stats})
        if backend.proc and not args.demo:  # the model is loaded anyway: make tomorrow's first question instant
            try:
                asst.warm_cache(tune, asst.assistant_context(cfg, now_local(), tune)[0])
            except Exception as e:
                log(f"assistant cache not prepared: {e}")


def cmd_digest(args):
    tune = load_tune(args)
    if args.export:
        return export_dataset(Path(args.export))
    stop_on_signals()
    now, cfg = now_local(), load_config()
    msgs = sorted((m for m in load_cache().values() if msg_time(m) >= window_start(now)), key=msg_time, reverse=True)
    docs = read_docs(cfg_path(cfg, "docs_dir", "~/Desktop/Notes"))
    jobs = pipeline.jobs_for(msgs, docs)
    live = Live(tune, args.stats)
    before = pipeline.load_digests()
    with Backend(tune, live) as backend:
        digests, stats = pipeline.run_map(tune, jobs, backend, live, rebuild=args.rebuild)
    live.close()
    for j in jobs:
        e = digests.get(j.key, {})
        state = "error" if e.get("error") else ("cached" if j.key in before and not args.rebuild else "new")
        print(f"{state:<7} {j.src[:22]:<22} {j.label:<40} {len(e.get('items', []))} items")
        for it in e.get("items", []):
            print(f"          {pipeline.item_line(dict(it, src=j.src))}")
    print(f"\n{stats['jobs']} digests: {stats['cached']} cached, {stats['digested']} new, {stats['failed']} failed")
    for line in live.summary():
        print(line)
    record_run("digest", tune, live, stats)


def export_dataset(path):
    """The digest cache as chat-format JSONL: a training set for a future LoRA fine-tune of the map stage.
    It contains your mail: keep it on this laptop."""
    tune = tunemod.load()
    prompts = {"email": tune.text("map", "prompt"), "note": tune.text("map", "note_prompt")}
    n = 0
    with open(path, "w") as f:
        for e in pipeline.load_digests().values():
            if "in" not in e or e.get("error"):
                continue
            f.write(json.dumps({"messages": [
                {"role": "system", "content": prompts[e["kind"]]}, {"role": "user", "content": e["in"]},
                {"role": "assistant", "content": json.dumps({"items": e["items"]}, ensure_ascii=False)}],
                "model": e.get("model")}, ensure_ascii=False) + "\n")
            n += 1
    os.chmod(path, 0o600)
    print(f"Wrote {n} examples to {path} (private: it contains your mail). Correct wrong ones before training.")


# ---------------------------------------------------------------- assistant

def startup_notice():
    if llm.refresh_running():
        log("a refresh (`brief refresh` or the nightly job) is using the model right now; answers wait "
            "for it to finish (follow it with `brief logs`)")


def timing_line(t):
    if not t:
        return ""
    return (f"(read {t.get('prompt_n', 0)} tok, {t.get('cache_n', 0)} from cache, "
            f"{t.get('prompt_per_second', 0):.1f} tok/s · wrote {t.get('predicted_n', 0)} tok, "
            f"{t.get('predicted_per_second', 0):.1f} tok/s)")


def cmd_chat(args):
    cfg = load_config()
    tune = load_tune(args)
    stop_on_signals()
    startup_notice()
    live = Live(tune, "off")  # tokens stream to the terminal; totals are kept for /stats and runs.jsonl
    backend = Backend(tune, live)
    sets = list(args.set or [])
    question = " ".join(args.question) if args.question else ""
    mode = asst.check_mode(args.context or tune.stage("chat").get("context", "plain"))
    try:
        if mode != "agent":  # the phone agent needs no model here; one starts if you switch /context
            if not llm.remote(tune):
                backend.power = PowerProfile(tune["runtime"]["power_profile"]).__enter__()
                live.power = backend.power.current()
            backend.proc, backend.started = llm.start_server(tune, wait=False), True  # loads while you type
        assistant = asst.Assistant(cfg, tune, mode)
        assistant.start(backend.proc, fetch=not args.no_fetch, quiet=not question)
        history, last = [], {}

        def say(msg):
            print(msg, flush=True)

        def ask_agent(q):
            print("phone agent › ", end="", flush=True)
            try:
                d = agentmod.ask(assistant.tune, q, history)
            except agentmod.AgentError as e:
                print(f"\n{e}")
                return
            for line in agentmod.steps_text(d):
                print(f"\n\033[2m  {line}\033[0m" if sys.stdout.isatty() else f"\n  {line}", end="")
            print(("\n" if d.get("steps") else "") + (d.get("answer") or "(no answer)"))
            if sys.stdout.isatty():
                print(f"\033[2m{d.get('seconds', '?')} s on the phone\033[0m")
            history.extend([{"role": "user", "content": q}, {"role": "assistant", "content": d.get("answer", "")}])

        def ask(q):
            assistant.wait_started(say)
            if assistant.mode == "agent":
                return ask_agent(q)
            if not llm.server_up(assistant.tune):  # e.g. the nightly refresh stopped the server we were sharing
                say("(starting the model again...)")
                backend.proc = llm.start_server(assistant.tune)
                assistant.invalidate()
            system, corpus = assistant.get()
            assistant.ready(say)
            live.begin("chat")
            print("assistant › ", end="", flush=True)
            msgs = asst.with_context(history + [{"role": "user", "content": q}], system, corpus, cfg,
                                     assistant.attached, assistant.mode)
            reply, t = llm.chat(assistant.tune, "chat", msgs, echo=True, live=live)
            live.end()
            last.clear()
            last.update(t or {})
            if sys.stdout.isatty() and t:
                print(f"\033[2m{timing_line(t)}\033[0m")
            history.extend([{"role": "user", "content": q}, {"role": "assistant", "content": reply}])

        if question:
            ask(question)
            return
        intro = {"plain": "Chat with the model (no mail or notes).",
                 "notes": "Your assistant, with your notes folder.",
                 "all": "Your personal assistant. Ask about your mail, notes and week.",
                 "agent": f"The phone agent at {agentmod.url(tune)}: it can check and do things on the phone (slow: 40 s+)."}
        print(f"{intro[mode]}   context: {mode} ({asst.MODES[mode]})\n"
              "  /context plain|notes|all|agent   /reset new conversation   /set key=value   /stats   /config   /quit"
              + ("   /refresh fetch new mail" if mode == "all" else "")
              + ("\n  /status   /log [N]   /keys   (the phone agent's state, requests and access keys)" if mode == "agent" else "")
              + ("" if args.no_fetch or mode != "all" else "\n(fetching new mail in the background; you can ask already)"))
        while True:
            try:
                q = input("\nyou › ").strip()
            except (EOFError, KeyboardInterrupt):
                print()
                break
            if q in ("/quit", "/exit", "/q"):
                break
            if q == "/reset":
                history.clear()
                print("(conversation cleared)")
            elif q == "/context" or q.startswith("/context "):
                new_mode = asst.ALIASES.get(q[8:].strip(), q[8:].strip())
                if new_mode not in asst.MODES:
                    print(f"context: {assistant.mode}. Switch with /context MODE: "
                          + ", ".join(f"{k} ({v})" for k, v in asst.MODES.items()))
                    continue
                assistant.wait_started(say)
                assistant.set_mode(new_mode)
                history.clear()
                if new_mode == "all" and not args.no_fetch:
                    from .fetch import fetch_quietly
                    say("(fetching new mail...)")
                    fetch_quietly(cfg)
                threading.Thread(target=assistant.get, daemon=True).start()  # read it in while you type
                print(f"(context: {new_mode}, {asst.MODES[new_mode]}; conversation cleared)")
            elif q == "/refresh":
                if assistant.mode != "all":
                    print("(/refresh fetches mail, which context all uses: /context all)")
                    continue
                assistant.wait_started(say)
                from .fetch import fetch_quietly
                fetch_quietly(cfg)
                threading.Thread(target=assistant.get, daemon=True).start()  # read it in while you type
            elif q.startswith("/set"):
                kv = q[4:].strip()
                if "=" not in kv:
                    print("usage: /set section.key=value   e.g. /set sampling.temperature=0.7  /set server.threads=3")
                    continue
                try:
                    new = load_tune(args, sets[len(args.set or []):] + [kv])
                except SystemExit as e:
                    print(e)
                    continue
                sets.append(kv)
                restart = new.launch_hash() != assistant.tune.launch_hash()
                assistant.tune = live.tune = new
                if restart:
                    assistant.wait_started(say)
                    say("(launch setting changed: restarting the model; the context is re-read from its cache)")
                    backend.restart(new)
                    assistant.invalidate()
                    threading.Thread(target=assistant.get, daemon=True).start()
                else:
                    say(f"(set {kv}; applies from the next question)")
            elif q == "/stats":
                print(timing_line(last) or "(no question asked yet)")
                for line in live.summary():
                    print(line)
            elif q == "/config":
                print(tunemod.show(assistant.tune))
            elif q.split()[0] in ("/status", "/log", "/keys"):
                parts = q.split()
                try:
                    agent_info(assistant.tune, parts[0][1:], int(parts[1]) if len(parts) > 1 and parts[1].isdigit() else 20)
                except agentmod.AgentError as e:
                    print(e)
            elif q.startswith("brief ") or q == "brief":
                print("(that's a terminal command: /quit first, then run it. Here you can use /status, /log [N], "
                      "/keys for the phone agent, /context, /reset, /stats, /config.)")
            elif q.startswith("/"):
                print(f"(unknown command {q.split()[0]}: try /context /reset /set /stats /config /status /log /keys /quit)")
            elif q:
                ask(q)
    finally:
        record_run("chat", tune, live)
        backend.close()


def cmd_ask(args):
    if not args.question:
        sys.exit('usage: brief ask "your question"')
    cmd_chat(args)


# ---------------------------------------------------------------- tuning

def agent_info(tune, what, n=20):
    """Print the phone agent's status, audit log or keys (`brief agent --status/--log/--keys`, /status /log /keys
    in chat). Raises agentmod.AgentError."""
    if what == "status":
        print(f"Phone agent:  {agentmod.url(tune)}  {'up' if agentmod.up(tune) else 'NOT reachable'}")
        print(agentmod.remote(tune, "list-keys") or "(no keys)")
    elif what == "log":
        for line in agentmod.remote(tune, "--log", str(n)).splitlines():
            try:
                e = json.loads(line)
                print(f"{e['ts'][5:16].replace('T', ' ')}  {e['who']:<12} {e['seconds']:>6}s  "
                      f"{','.join(e['tools']) or '-':<28} {e['query'][:70]}")
            except (ValueError, KeyError):
                print(line)
    elif what == "keys":
        print(agentmod.remote(tune, "list-keys") or "(no keys)")


def cmd_agent(args):
    tune = load_tune(args)
    try:
        if args.status:
            agent_info(tune, "status")
        elif args.log is not None:
            agent_info(tune, "log", args.log)
        elif args.keys:
            agent_info(tune, "keys")
        elif args.add_key:
            extra = ["--per-hour", str(args.per_hour)] if args.per_hour is not None else []
            k = agentmod.remote(tune, "add-key", args.add_key, "--tools", args.tools, *extra)
            print(f"Key for {args.add_key} (shown once; send it privately):\n{k}\n"
                  f"They use it at {agentmod.url(tune)} (browser), or with device-bench/termux/agent/phone-agent.py.")
        elif args.remove_key:
            print(agentmod.remote(tune, "remove-key", args.remove_key))
        else:
            args.context, args.no_fetch = "agent", True
            cmd_chat(args)
    except agentmod.AgentError as e:
        sys.exit(str(e))


def cmd_config(args):
    tune = load_tune(args)
    if args.action == "edit":
        subprocess.run([os.environ.get("EDITOR", "nano"), str(TUNE)])
    elif args.action == "cmd":
        import shlex
        print(" ".join(shlex.quote(a) for a in tunemod.server_argv(tune)))
    else:
        print(tunemod.show(tune))


def cmd_bench(args):
    from . import bench
    bench.run(load_tune(args), dry=args.dry_run)


def cmd_eval(args):
    from . import evalset
    if args.action == "init":
        return evalset.init(args.n)
    stop_on_signals()
    tune = load_tune(args)
    live = Live(tune, args.stats)
    with Backend(tune, live) as backend:
        summary = evalset.run(tune, backend, live)
    live.close()
    record_run("eval", tune, live, {"eval": summary})


def cmd_llm(args):
    """Run llama-server in the foreground with the resolved settings (start-llm.sh calls this)."""
    tune = load_tune(args)
    argv = tunemod.server_argv(tune) + list(args.extra or [])
    os.environ["LD_LIBRARY_PATH"] = f"{os.path.dirname(argv[0])}:{os.environ.get('LD_LIBRARY_PATH', '')}"
    os.execv(argv[0], argv)


# ---------------------------------------------------------------- mail and housekeeping

def cmd_fetch(args):
    now, cfg = now_local(), load_config()
    since = window_start(now)
    msgs, errors = fetch_all(cfg, since, now)
    for m in msgs:
        print(f"{msg_time(m):%a %d %b %H:%M}  {m['source']:<10} {'[bulk] ' if m['bulk'] else ''}"
              f"{m['from'][:40]:<40}  {m['subject'][:70]}")
    print(f"\n{len(msgs)} messages since {since:%a %d %b}" + (f", {len(errors)} source errors" if errors else ""))


def cmd_login(args):
    cfg = load_config()
    src = next((s for s in cfg.get("source", []) if s.get("name", "").lower() == args.name.lower()), None)
    if not src:
        sys.exit(f"No source named {args.name!r} in {CONFIG}")
    name, kind = src["name"], src.get("type", "imap")
    if kind in ("webmail", "imap"):
        import getpass
        import keyring
        default = credentials(src)[0]
        user = input(f"{name} username{f' [{default}]' if default else ''}: ").strip() or default
        pw = getpass.getpass(f"{name} password (saved in your GNOME keyring, not in a file): ")
        if not user or not pw:
            sys.exit("Username and password are both needed.")
        keyring.set_password(KEYRING, f"{name}:user", user)
        keyring.set_password(KEYRING, name, pw)
        print(f"Saved. Testing {name}...")
        now = now_local()
        since = window_start(now)
        try:
            msgs = (fetch_imap(src, since) if kind == "imap" else scrape_webmail(src, since, now)) or []
        except Exception as e:
            sys.exit(f"Test failed: {e}")
        cache = load_cache()
        for m in msgs:
            m["seen"] = cache.get(m["key"], {}).get("seen", now.isoformat())
            cache[m["key"]] = m
        save_cache(cache, now)
        errors = [e for e in (json.loads(ERRORS.read_text()) if ERRORS.exists() else []) if not e.startswith(f"{name}:")]
        ERRORS.write_text(json.dumps(errors))
        print(f"Works: {len(msgs)} messages from {name}. `brief chat` will include them.")
        return
    from playwright.sync_api import sync_playwright
    with sync_playwright() as p:
        exe = p.chromium.executable_path
    PROFILES.mkdir(mode=0o700, exist_ok=True)
    profile = PROFILES / name
    print(f"Sign in to {name} in the browser window that opens, wait for your inbox, then close the window.")
    # A plain browser (not automation-controlled), so Google's sign-in accepts it.
    # --password-store=basic matches what the headless scraper uses, so the saved session is readable.
    subprocess.run([exe, f"--user-data-dir={profile}", "--password-store=basic",
                    "--no-first-run", "--no-default-browser-check", "https://mail.google.com/mail/u/0/"],
                   stderr=subprocess.DEVNULL)
    print("Saved. Test it with: brief fetch")


def cmd_status(args):
    now, cfg = now_local(), load_config()
    tune = load_tune(args)
    notes_dir = cfg_path(cfg, "notes_dir", "~/Desktop/Headlines")
    docs_dir = cfg_path(cfg, "docs_dir", "~/Desktop/Notes")
    path = note_path(notes_dir, now)
    print(f"This week's note: {path}")
    print("  " + (f"last refreshed {time.strftime('%a %d %b %H:%M', time.localtime(path.stat().st_mtime))}"
                  if path.exists() else "not created yet (run: brief refresh)"))
    n_docs = len([p for p in docs_dir.rglob("*") if p.is_file()]) if docs_dir.is_dir() else 0
    print(f"Notes folder:     {docs_dir} ({n_docs} files)")
    print("Mail sources:")
    for s in cfg.get("source", []):
        kind = s.get("type", "imap")
        if kind in ("imap", "webmail"):
            state = ("username + password saved" if all(credentials(s))
                     else f"needs credentials (run: brief login {s['name']})")
        else:
            state = "signed in" if (PROFILES / s["name"]).exists() else f"not signed in (run: brief login {s['name']})"
        problem = next((e for e in (json.loads(ERRORS.read_text()) if ERRORS.exists() else [])
                        if e.startswith(f"{s.get('name')}:")), "")
        state += f"; last fetch failed: {problem.split(':', 1)[1].strip()}" if problem else ""
        print(f"  {s.get('name', '?'):<12} {kind:<10} {state}")
    print(f"Mail cache:       {len(load_cache())} messages (last {KEEP_DAYS} days)")
    n_dig = len([k for k in pipeline.load_digests() if not k.startswith("reduce:")]) if DIGESTS.exists() else 0
    print(f"Digest cache:     {n_dig} digested emails/notes")
    print(f"Phone agent:      {agentmod.url(tune)} ({'up' if agentmod.up(tune) else 'not reachable'}; brief agent)")
    print(f"LLM:              {tune.model_name()} (profile {tune.profile or '-'}; "
          f"{'running' if llm.server_up(tune) else 'not reachable' if llm.remote(tune) else 'stopped, starts automatically'}"
          f"{' at ' + tune.url() if llm.remote(tune) else ''}); settings: brief config show")
    if RUNS.exists():
        lastrun = json.loads(RUNS.read_text().splitlines()[-1])
        print(f"Last run:         {lastrun['cmd']} {lastrun['ts'][:16]} · {lastrun.get('total_s')}s · {lastrun['model']}")
    enabled = subprocess.run(["systemctl", "--user", "is-enabled", f"{UNIT}.timer"],
                             capture_output=True, text=True).stdout.strip()
    print(f"Nightly refresh:  {enabled if enabled not in ('', 'not-found') else 'not installed (run: brief enable)'}")
    if enabled == "enabled":
        nxt = subprocess.run(["systemctl", "--user", "show", f"{UNIT}.timer", "-p", "NextElapseUSecRealtime",
                              "--value"], capture_output=True, text=True).stdout.strip()
        print(f"  next run: {nxt}")


def cmd_open(args):
    path = note_path(cfg_path(load_config(), "notes_dir", "~/Desktop/Headlines"), now_local())
    if not path.exists():
        sys.exit(f"{path} doesn't exist yet. Run: brief refresh")
    subprocess.Popen(["xdg-open", str(path)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def cmd_enable(args):
    units = Path.home() / ".config/systemd/user"
    units.mkdir(parents=True, exist_ok=True)
    (units / f"{UNIT}.service").write_text(f"""[Unit]
Description=briefbot: refresh this week's note in ~/Desktop/Headlines

[Service]
Type=oneshot
ExecStart={ROOT}/brief refresh
Nice=10
TimeoutStartSec=1h
""")
    (units / f"{UNIT}.timer").write_text("""[Unit]
Description=Refresh the weekly briefing note every night at 00:00

[Timer]
OnCalendar=*-*-* 00:00:00
Persistent=true

[Install]
WantedBy=timers.target
""")
    subprocess.run(["systemctl", "--user", "daemon-reload"], check=True)
    subprocess.run(["systemctl", "--user", "enable", "--now", f"{UNIT}.timer"], check=True)
    print("Nightly refresh enabled (00:00; if the laptop was off or asleep then, it runs at next wake-up).")


def cmd_disable(args):
    subprocess.run(["systemctl", "--user", "disable", "--now", f"{UNIT}.timer"])
    print("Nightly refresh disabled. Re-enable with: brief enable")


def cmd_logs(args):
    subprocess.run(["journalctl", "--user", "-u", f"{UNIT}.service", "-n", "60", "--no-pager"])


# ---------------------------------------------------------------- main

def main():
    ap = argparse.ArgumentParser(prog="brief", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", metavar="COMMAND")

    def tuned(p, stats=True):
        p.add_argument("--profile", help="apply [profiles.NAME] from tune.toml")
        p.add_argument("--set", action="append", metavar="KEY=VALUE", help="override a tune.toml value (repeatable)")
        if stats:
            p.add_argument("--stats", choices=["panel", "plain", "off"], help="live stats display (default: auto)")
        return p

    r = tuned(sub.add_parser("refresh", help="rebuild this week's note now"))
    r.add_argument("--demo", action="store_true", help="use built-in fake emails instead of your mail")
    r.add_argument("--out", type=Path, help="write the note to this folder instead")
    for name, help_ in [("ask", "one-shot question to your assistant"), ("chat", "interactive assistant")]:
        c = tuned(sub.add_parser(name, help=help_), stats=False)
        c.add_argument("question", nargs="*", help="the question" + ("" if name == "ask" else " (optional)"))
        c.add_argument("--no-fetch", action="store_true", help="use cached mail, don't fetch first")
        c.add_argument("--context", choices=["plain", "notes", "all", "agent"],
                       help="what the assistant sees: plain = just the model (default, [stage.chat] context), "
                            "notes = your notes folder, all = mail and notes, agent = the phone agent (tools on the phone)")
    ag = tuned(sub.add_parser("agent", help="the phone agent: ask it to check or do things on the phone"), stats=False)
    ag.add_argument("question", nargs="*", help="the request (none = interactive)")
    ag.add_argument("--status", action="store_true", help="is the agent reachable; your keys")
    ag.add_argument("--log", type=int, nargs="?", const=20, metavar="N", help="last N requests from its audit log")
    ag.add_argument("--keys", action="store_true", help="list access keys")
    ag.add_argument("--add-key", metavar="NAME", help="make a key for someone (printed once)")
    ag.add_argument("--tools", default="guest", help="with --add-key: guest (default), all, or tool1,tool2")
    ag.add_argument("--per-hour", type=int, help="with --add-key: request limit (default 30; all = unlimited)")
    ag.add_argument("--remove-key", metavar="NAME", help="revoke someone's key")
    d = tuned(sub.add_parser("digest", help="run the map stage only; show cache hits/misses"))
    d.add_argument("--rebuild", action="store_true", help="digest everything again, ignoring the cache")
    d.add_argument("--export", metavar="FILE", help="write the digest cache as a JSONL training set (no LLM)")
    b = tuned(sub.add_parser("bench", help="llama-bench sweep from [bench] in tune.toml"), stats=False)
    b.add_argument("--dry-run", action="store_true", help="only print the llama-bench command")
    e = tuned(sub.add_parser("eval", help="score the digest stage on eval/cases/"))
    e.add_argument("action", nargs="?", choices=["run", "init"], default="run")
    e.add_argument("--n", type=int, default=40, help="init: number of stubs to create")
    cf = tuned(sub.add_parser("config", help="show or edit tune.toml"), stats=False)
    cf.add_argument("action", nargs="?", choices=["show", "edit", "cmd"], default="show")
    lm = tuned(sub.add_parser("llm"), stats=False)  # hidden helper for start-llm.sh
    lm.add_argument("extra", nargs=argparse.REMAINDER)
    sub.add_parser("fetch", help="fetch mail from all sources and list it (no LLM)")
    lg = sub.add_parser("login", help="sign in to a mail source")
    lg.add_argument("name", help="source name from config.toml, e.g. Gmail")
    tuned(sub.add_parser("status", help="show sources, timer and current note"), stats=False)
    for name, help_ in [("open", "open this week's note"), ("enable", "turn on the nightly 00:00 refresh"),
                        ("disable", "turn off the nightly refresh"), ("logs", "show recent nightly-run logs")]:
        sub.add_parser(name, help=help_)
    args = ap.parse_args()
    if not args.cmd:
        ap.print_help()
        return
    globals()[f"cmd_{args.cmd}"](args)
