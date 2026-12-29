#!/usr/bin/env python3
"""Client for the phone agent (any computer with Python 3; standard library only).

  phone-agent.py "how much storage is free?"     one question
  phone-agent.py                                 interactive (keeps the conversation; /reset, /quit)

Settings (flags or environment):
  --url  / PHONE_AGENT_URL   e.g. http://moto-g6:8090 (Tailscale name) or http://100.x.y.z:8090
  --key  / PHONE_AGENT_KEY   your key (pa-...); ask the phone's owner for one
"""
import argparse
import json
import os
import sys
import time
import urllib.error
import urllib.request


def ask(url, key, query, history):
    req = urllib.request.Request(url.rstrip("/") + "/v1/agent",
                                 data=json.dumps({"query": query, "history": history}).encode(),
                                 headers={"Content-Type": "application/json", "Authorization": f"Bearer {key}"})
    try:
        with urllib.request.urlopen(req, timeout=1800) as r:
            return json.load(r)
    except urllib.error.HTTPError as e:
        try:
            msg = json.load(e).get("error", {}).get("message", "")
        except Exception:
            msg = ""
        raise SystemExit(f"error {e.code}: {msg or e.reason}") from None
    except urllib.error.URLError as e:
        raise SystemExit(f"cannot reach {url}: {e.reason} (on Tailscale? is the phone online?)") from None


def show(d, t0):
    for s in d.get("steps", []):
        print(f"\033[2m  → {s['tool']}({json.dumps(s['args'], ensure_ascii=False)})\033[0m")
    print(d.get("answer", ""))
    print(f"\033[2m  ({time.time() - t0:.0f} s)\033[0m")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("query", nargs="*")
    ap.add_argument("--url", default=os.environ.get("PHONE_AGENT_URL", "http://moto-g6:8090"))
    ap.add_argument("--key", default=os.environ.get("PHONE_AGENT_KEY", ""))
    a = ap.parse_args()
    if not a.key:
        sys.exit("needs a key: --key pa-... or PHONE_AGENT_KEY=pa-...")
    if a.query:
        t0 = time.time()
        return show(ask(a.url, a.key, " ".join(a.query), []), t0)
    history = []
    print(f"Phone agent at {a.url}. Answers take 20 s to a few minutes. /reset clears, /quit exits.")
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
            continue
        if q:
            t0 = time.time()
            d = ask(a.url, a.key, q, history)
            show(d, t0)
            history += [{"role": "user", "content": q}, {"role": "assistant", "content": d.get("answer", "")}]


if __name__ == "__main__":
    main()
