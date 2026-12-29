"""Client for the phone agent (device-bench/termux/agent/agent.py, port 8090 on the phone): `brief agent` and
`brief chat --context agent`. Settings: [agent] in tune.toml. See PHONE-AGENT.md."""
import json
import shlex
import subprocess
import urllib.error
import urllib.request

_keys = {}


class AgentError(RuntimeError):
    pass


def url(tune):
    return tune["agent"]["url"].rstrip("/")


def key(tune):
    """$PHONE_AGENT_KEY, else the output of [agent] key_cmd (default: ssh phone cat .agent-key)."""
    import os
    if os.environ.get("PHONE_AGENT_KEY"):
        return os.environ["PHONE_AGENT_KEY"]
    cmd = tune["agent"]["key_cmd"]
    if cmd not in _keys:
        try:  # stdin=DEVNULL: ssh would otherwise swallow what you type into `brief chat`
            r = subprocess.run(cmd, shell=True, capture_output=True, text=True, timeout=30, stdin=subprocess.DEVNULL)
        except subprocess.TimeoutExpired:
            raise AgentError(f"[agent] key_cmd timed out: {cmd}") from None
        if r.returncode != 0 or not r.stdout.strip():
            raise AgentError(f"[agent] key_cmd failed ({cmd}): {(r.stderr or r.stdout).strip() or 'no output'}")
        _keys[cmd] = r.stdout.strip()
    return _keys[cmd]


def up(tune):
    try:
        with urllib.request.urlopen(url(tune) + "/health", timeout=5) as r:
            return r.status == 200
    except Exception:
        return False


def ask(tune, query, history=()):
    """-> {"answer", "steps", "seconds"}. history: [{"role": "user"|"assistant", "content"}]."""
    req = urllib.request.Request(url(tune) + "/v1/agent",
                                 data=json.dumps({"query": query, "history": list(history)}).encode(),
                                 headers={"Content-Type": "application/json", "Authorization": f"Bearer {key(tune)}"})
    try:
        with urllib.request.urlopen(req, timeout=1800) as r:
            return json.load(r)
    except urllib.error.HTTPError as e:
        try:
            msg = json.load(e).get("error", {}).get("message", "")
        except Exception:
            msg = ""
        raise AgentError(f"phone agent {e.code}: {msg or e.reason}") from None
    except urllib.error.URLError as e:
        raise AgentError(f"phone agent at {url(tune)} not reachable ({e.reason}). Is the phone on the network? "
                         f"Check: curl {url(tune)}/health; restart: ssh {tune['agent']['ssh_host']} sh .termux/boot/10-llm") from None


def steps_text(d):
    return [f"→ {s['tool']}({json.dumps(s['args'], ensure_ascii=False)})" for s in d.get("steps", [])]


def remote(tune, *args):
    """Run ~/agent/agent.py on the phone over ssh (key management, log). Returns stdout."""
    host = tune["agent"]["ssh_host"]
    cmd = "python agent/agent.py " + " ".join(shlex.quote(a) for a in args) if args[0] != "--log" else \
        f"tail -n {int(args[1])} agent/agent.log"
    r = subprocess.run(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", host, cmd],
                       capture_output=True, text=True, timeout=60, stdin=subprocess.DEVNULL)
    if r.returncode != 0:
        raise AgentError(f"ssh {host}: {(r.stderr or r.stdout).strip()}")
    return r.stdout.rstrip()
