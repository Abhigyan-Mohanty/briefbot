#!/data/data/com.termux/files/usr/bin/python
"""Phone agent: the phone's LLM (llama-server on 127.0.0.1:8080) with a fixed set of safe tools.

Runs in Termux on the phone, installed as ~/agent/agent.py, started by ~/.termux/boot/10-llm.
Standard library only. Every caller needs a key; each key has its own list of allowed tools.

  python ~/agent/agent.py serve                      run the HTTP server (port 8090)
  python ~/agent/agent.py add-key NAME [--tools a,b] [--per-hour N]   new key (printed once)
  python ~/agent/agent.py list-keys | remove-key NAME
  python ~/agent/agent.py ask "QUESTION"             one query from the phone's own shell (owner rights)

HTTP (Authorization: Bearer <key>):
  GET  /                      small chat page (asks for the key; kept in the browser only)
  GET  /health                no key needed
  POST /v1/agent              {"query": "...", "history": [{"role": "user"|"assistant", "content": "..."}]}
                              -> {"answer": "...", "steps": [{"tool", "args", "result"}], "seconds": n}
  POST /v1/chat/completions   OpenAI-compatible (model "phone-agent"; "stream": true sends one chunk)
  GET  /v1/models

There is no shell tool on purpose: the model can only use the tools below, inside ~/agent-files, and run
scripts that you put in ~/agent-scripts yourself.
"""
import ast
import datetime as dt
import hashlib
import json
import math
import operator
import os
import secrets
import shutil
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

HOME = Path.home()
DIR = HOME / "agent"
CONFIG = DIR / "config.json"
LOG = DIR / "agent.log"
SANDBOX = HOME / "agent-files"
SCRIPTS = HOME / "agent-scripts"
DEFAULTS = {"host": "0.0.0.0", "port": 8090, "llm_url": "http://127.0.0.1:8080", "llm_key_file": "~/.llm-key",
            "max_steps": 4, "max_tokens": 400, "max_waiting": 4, "keys": {}}
GUEST_TOOLS = ["get_time", "calculator", "phone_status", "list_files", "read_file"]
MAX_BODY, MAX_QUERY, MAX_FILE_READ, MAX_FILE_WRITE, MAX_RESULT = 65536, 4000, 20000, 100000, 3000

SYSTEM = """You are an assistant running on the user's Android phone (a moto g6). You can use tools to look \
things up and do things on the phone; they are the only way you can act. Rules:
- Use a tool when the question needs live information from the phone or a file; otherwise just answer.
- Never claim you did something unless a tool result shows it. If a tool fails, say so plainly.
- Files: paths are relative to the agent folder (e.g. "notes/todo.txt"); you cannot reach other folders.
- Only call a tool that directly serves the request. If none of your tools can do what is asked, do not call
  any tool: say you can't do that here (this caller may have fewer tools than others).
- Keep answers short and practical."""


# ---------------------------------------------------------------- config and keys

def load_config():
    cfg = dict(DEFAULTS)
    if CONFIG.exists():
        cfg.update(json.loads(CONFIG.read_text()))
    return cfg


def save_config(cfg):
    DIR.mkdir(exist_ok=True)
    tmp = CONFIG.with_suffix(".tmp")
    tmp.write_text(json.dumps(cfg, indent=1))
    tmp.chmod(0o600)
    tmp.replace(CONFIG)


def key_hash(key):
    return hashlib.sha256(key.encode()).hexdigest()


def who(cfg, key):
    """The key's entry ({"name", "tools", "per_hour"}) or None. Keys are stored as sha256 hashes only."""
    return cfg["keys"].get(key_hash(key)) if key else None


# ---------------------------------------------------------------- tools

def _in_sandbox(path):
    SANDBOX.mkdir(exist_ok=True)
    p = (SANDBOX / str(path or "").lstrip("/")).resolve()
    root = SANDBOX.resolve()
    if p != root and root not in p.parents:
        raise ValueError("path is outside the agent folder")
    return p


def _run(argv, timeout=15):
    r = subprocess.run(argv, capture_output=True, text=True, timeout=timeout, stdin=subprocess.DEVNULL)
    return (r.stdout or r.stderr).strip()


def _termux_api(cmd, *args):
    """Termux:API commands hang if the Termux:API app is missing: always with a timeout."""
    if not shutil.which(cmd):
        return None
    try:
        return _run([cmd, *args], timeout=10)
    except subprocess.TimeoutExpired:
        return None


def t_get_time():
    return dt.datetime.now().astimezone().strftime("%A %d %B %Y, %H:%M %Z")


_OPS = {ast.Add: operator.add, ast.Sub: operator.sub, ast.Mult: operator.mul, ast.Div: operator.truediv,
        ast.FloorDiv: operator.floordiv, ast.Mod: operator.mod, ast.Pow: operator.pow,
        ast.USub: operator.neg, ast.UAdd: operator.pos}
_FUNCS = {k: getattr(math, k) for k in ("sqrt", "log", "log10", "exp", "sin", "cos", "tan", "floor", "ceil")}
_FUNCS.update(abs=abs, round=round, min=min, max=max)


def t_calculator(expression):
    def ev(n):
        if isinstance(n, ast.Expression):
            return ev(n.body)
        if isinstance(n, ast.Constant) and isinstance(n.value, (int, float)):
            return n.value
        if isinstance(n, ast.BinOp) and type(n.op) in _OPS:
            a, b = ev(n.left), ev(n.right)
            if isinstance(n.op, ast.Pow) and abs(b) > 100:
                raise ValueError("exponent too large")
            return _OPS[type(n.op)](a, b)
        if isinstance(n, ast.UnaryOp) and type(n.op) in _OPS:
            return _OPS[type(n.op)](ev(n.operand))
        if isinstance(n, ast.Call) and isinstance(n.func, ast.Name) and n.func.id in _FUNCS and not n.keywords:
            return _FUNCS[n.func.id](*[ev(a) for a in n.args])
        if isinstance(n, ast.Name) and n.id in ("pi", "e"):
            return getattr(math, n.id)
        raise ValueError("only numbers, + - * / // % **, and sqrt log exp sin cos tan floor ceil abs round min max")
    return str(ev(ast.parse(str(expression), mode="eval")))


def t_phone_status(what="all"):
    out = {}
    if what in ("battery", "all"):
        b = _termux_api("termux-battery-status")
        out["battery"] = json.loads(b) if b and b.startswith("{") else "unavailable (needs the Termux:API app)"
    if what in ("storage", "all"):
        for label, path in (("internal", HOME), ("shared", Path("/sdcard"))):
            try:
                s = os.statvfs(path)
                out[f"storage_{label}"] = f"{s.f_bavail * s.f_frsize / 1e9:.1f} GB free of {s.f_blocks * s.f_frsize / 1e9:.1f} GB"
            except OSError:
                pass
    if what in ("memory", "all"):
        try:
            mi = dict(l.split(":", 1) for l in Path("/proc/meminfo").read_text().splitlines())
            out["memory"] = f"{int(mi['MemAvailable'].split()[0]) / 1e6:.2f} GB available of {int(mi['MemTotal'].split()[0]) / 1e6:.2f} GB"
        except (OSError, KeyError, ValueError):
            out["memory"] = "unavailable"
    if what in ("uptime", "all"):
        try:
            secs = float(Path("/proc/uptime").read_text().split()[0])
            out["uptime"] = f"{int(secs // 86400)}d {int(secs % 86400 // 3600)}h {int(secs % 3600 // 60)}m"
        except OSError:
            pass
    if what in ("network", "all"):
        ips = []
        for target in ("10.255.255.255", "100.100.100.100"):  # LAN route, Tailscale route
            try:
                with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
                    s.connect((target, 1))
                    ips.append(s.getsockname()[0])
            except OSError:
                pass
        out["ip_addresses"] = sorted(set(ips)) or "no network"
        wifi = _termux_api("termux-wifi-connectioninfo")
        if wifi and wifi.startswith("{"):
            w = json.loads(wifi)
            out["wifi"] = {k: w.get(k) for k in ("ssid", "rssi", "link_speed_mbps")}
    return json.dumps(out)


def t_list_files(path=""):
    p = _in_sandbox(path)
    if not p.exists():
        return f"not found: {path or '/'}"
    if p.is_file():
        return f"{path} is a file ({p.stat().st_size} bytes)"
    items = sorted(p.iterdir())[:200]
    lines = [f"{i.relative_to(SANDBOX.resolve())}{'/' if i.is_dir() else f'  ({i.stat().st_size} bytes)'}" for i in items]
    return "\n".join(lines) or "(empty folder)"


def t_read_file(path):
    p = _in_sandbox(path)
    if not p.is_file():
        return f"not a file: {path}"
    data = p.read_bytes()[:MAX_FILE_READ]
    return data.decode("utf-8", "replace") + ("\n…(truncated)" if p.stat().st_size > MAX_FILE_READ else "")


def t_write_file(path, content, append=False):
    p = _in_sandbox(path)
    if not path or p == SANDBOX.resolve():
        raise ValueError("give a file name")
    if len(content) > MAX_FILE_WRITE:
        raise ValueError(f"content too long (max {MAX_FILE_WRITE} chars)")
    p.parent.mkdir(parents=True, exist_ok=True)
    with open(p, "a" if append else "w", encoding="utf-8") as f:
        f.write(content)
    return f"{'appended to' if append else 'wrote'} {path} ({p.stat().st_size} bytes now)"


def t_delete_file(path):
    p = _in_sandbox(path)
    if not p.is_file():
        return f"not a file: {path}"
    p.unlink()
    return f"deleted {path}"


def t_notify(title, message):
    r = _termux_api("termux-notification", "--title", str(title)[:100], "--content", str(message)[:1000])
    return "notification shown" if r is not None else "unavailable (needs the Termux:API app)"


def scripts():
    SCRIPTS.mkdir(exist_ok=True)
    return sorted(p.name for p in SCRIPTS.iterdir() if p.is_file() and os.access(p, os.X_OK))


def t_run_script(name):
    if name not in scripts():
        return f"no such script. Available: {', '.join(scripts()) or 'none'}"
    try:
        r = subprocess.run([str(SCRIPTS / name)], capture_output=True, text=True, timeout=60,
                           cwd=SANDBOX, stdin=subprocess.DEVNULL)
    except subprocess.TimeoutExpired:
        return "script timed out after 60 s"
    return f"exit code {r.returncode}\n{(r.stdout + r.stderr).strip()}"


def _fn(name, desc, props=None, required=()):
    return {"type": "function", "function": {"name": name, "description": desc, "parameters": {
        "type": "object", "properties": props or {}, "required": list(required)}}}


S = {"type": "string"}
TOOLS = {
    "get_time": (t_get_time, _fn("get_time", "Current date and time on the phone.")),
    "calculator": (t_calculator, _fn("calculator", "Evaluate arithmetic, e.g. '12*(3+4)' or 'sqrt(2)'.",
                                     {"expression": S}, ["expression"])),
    "phone_status": (t_phone_status, _fn("phone_status", "The phone's battery, storage, memory, uptime or network.",
                                         {"what": {"type": "string", "enum": ["battery", "storage", "memory", "uptime", "network", "all"]}},
                                         ["what"])),
    "list_files": (t_list_files, _fn("list_files", "List files in the agent folder (or a subfolder of it).",
                                     {"path": {"type": "string", "description": "subfolder, '' for the top"}})),
    "read_file": (t_read_file, _fn("read_file", "Read a text file from the agent folder.", {"path": S}, ["path"])),
    "write_file": (t_write_file, _fn("write_file", "Create, overwrite or append to a text file in the agent folder.",
                                     {"path": S, "content": S, "append": {"type": "boolean"}}, ["path", "content"])),
    "delete_file": (t_delete_file, _fn("delete_file", "Delete a file in the agent folder.", {"path": S}, ["path"])),
    "notify": (t_notify, _fn("notify", "Show a notification on the phone's screen.",
                             {"title": S, "message": S}, ["title", "message"])),
    "run_script": (t_run_script, None),  # description built at call time: lists the scripts available
}


def tool_specs(allowed):
    specs = []
    for name in allowed:
        if name == "run_script":
            specs.append(_fn("run_script", "Run one of the owner's prepared scripts on the phone. Available: "
                             + (", ".join(scripts()) or "none"), {"name": S}, ["name"]))
        elif name in TOOLS:
            specs.append(TOOLS[name][1])
    return specs


def call_tool(name, args, allowed):
    if name not in allowed or name not in TOOLS:
        return f"tool {name!r} is not available"
    try:
        return str(TOOLS[name][0](**(args or {})))[:MAX_RESULT]
    except TypeError as e:
        return f"bad arguments for {name}: {e}"
    except Exception as e:
        return f"{name} failed: {e}"


# ---------------------------------------------------------------- the agent loop

_llm_slot = threading.Semaphore(1)  # llama-server has one slot: one agent run at a time
_waiting = [0]
_waiting_lock = threading.Lock()


class Busy(Exception):
    pass


def llm(cfg, messages, tools):
    key = Path(os.path.expanduser(cfg["llm_key_file"])).read_text().strip()
    body = {"messages": messages, "max_tokens": cfg["max_tokens"], "temperature": 0, "cache_prompt": True}
    if tools:
        body["tools"] = tools
    req = urllib.request.Request(cfg["llm_url"] + "/v1/chat/completions", data=json.dumps(body).encode(),
                                 headers={"Content-Type": "application/json", "Authorization": f"Bearer {key}"})
    with urllib.request.urlopen(req, timeout=1800) as r:
        return json.load(r)["choices"][0]["message"]


def run_agent(cfg, user, query, history=()):
    """-> (answer, steps). Tools are limited to the caller's key."""
    allowed = GUEST_TOOLS if user.get("tools") == "guest" else (list(TOOLS) if user.get("tools") == "all"
                                                               else [t for t in user.get("tools", []) if t in TOOLS])
    tools = tool_specs(allowed)
    msgs = [{"role": "system", "content": SYSTEM + "\nYour tools for this caller: " + ", ".join(allowed) + "."}]
    msgs += [{"role": m["role"], "content": str(m.get("content", ""))[:MAX_QUERY]}
             for m in list(history)[-10:] if m.get("role") in ("user", "assistant")]
    msgs.append({"role": "user", "content": f"{query[:MAX_QUERY]}\n\n(Now: {t_get_time()})"})
    steps = []
    with _waiting_lock:
        if _waiting[0] >= cfg["max_waiting"]:
            raise Busy()
        _waiting[0] += 1
    try:
        with _llm_slot:
            for _ in range(cfg["max_steps"]):
                m = llm(cfg, msgs, tools)
                calls = m.get("tool_calls") or []
                if not calls:
                    return (m.get("content") or "").strip(), steps
                msgs.append({"role": "assistant", "content": m.get("content") or "", "tool_calls": calls})
                for c in calls:
                    name = c.get("function", {}).get("name", "")
                    try:
                        args = json.loads(c.get("function", {}).get("arguments") or "{}")
                    except ValueError:
                        args = {}
                    result = call_tool(name, args, allowed)
                    steps.append({"tool": name, "args": args, "result": result[:500]})
                    msgs.append({"role": "tool", "tool_call_id": c.get("id", ""), "content": result})
            m = llm(cfg, msgs + [{"role": "user", "content": "Answer now from the tool results above."}], None)
            return (m.get("content") or "").strip(), steps
    finally:
        with _waiting_lock:
            _waiting[0] -= 1


def audit(entry):
    with open(LOG, "a") as f:
        f.write(json.dumps(entry, ensure_ascii=False) + "\n")


# ---------------------------------------------------------------- HTTP server

_rate = {}  # key hash -> [timestamps of the last hour]
_rate_lock = threading.Lock()


def rate_ok(khash, per_hour):
    if not per_hour:
        return True
    now = time.time()
    with _rate_lock:
        recent = [t for t in _rate.get(khash, []) if now - t < 3600]
        if len(recent) >= per_hour:
            _rate[khash] = recent
            return False
        _rate[khash] = recent + [now]
        return True


PAGE = (DIR / "page.html")


class Handler(BaseHTTPRequestHandler):
    server_version = "phone-agent"

    def log_message(self, fmt, *args):  # quiet: requests go to agent.log via audit()
        pass

    def send(self, code, obj, ctype="application/json"):
        data = obj if isinstance(obj, bytes) else json.dumps(obj, ensure_ascii=False).encode()
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def caller(self):
        cfg = load_config()
        auth = self.headers.get("Authorization", "")
        key = auth[7:].strip() if auth.startswith("Bearer ") else ""
        return cfg, key_hash(key) if key else "", who(cfg, key)

    def do_GET(self):
        if self.path == "/health":
            return self.send(200, {"status": "ok"})
        if self.path in ("/", "/index.html"):
            return self.send(200, PAGE.read_bytes() if PAGE.exists() else b"no page", "text/html; charset=utf-8")
        cfg, _, user = self.caller()
        if not user:
            return self.send(401, {"error": {"message": "missing or unknown key"}})
        if self.path == "/v1/models":
            return self.send(200, {"object": "list", "data": [{"id": "phone-agent", "object": "model"}]})
        self.send(404, {"error": {"message": "not found"}})

    def do_POST(self):
        cfg, khash, user = self.caller()
        if not user:
            return self.send(401, {"error": {"message": "missing or unknown key"}})
        n = int(self.headers.get("Content-Length") or 0)
        if n > MAX_BODY:
            return self.send(413, {"error": {"message": "request too large"}})
        try:
            body = json.loads(self.rfile.read(n) or b"{}")
        except ValueError:
            return self.send(400, {"error": {"message": "body must be JSON"}})
        if self.path == "/v1/agent":
            query, history = str(body.get("query", "")), body.get("history") or []
        elif self.path == "/v1/chat/completions":
            msgs = [m for m in body.get("messages", []) if m.get("role") in ("user", "assistant")]
            if not msgs or msgs[-1]["role"] != "user":
                return self.send(400, {"error": {"message": "the last message must be from the user"}})
            content = msgs[-1].get("content")
            if isinstance(content, list):  # OpenAI content parts
                content = "\n".join(p.get("text", "") for p in content if isinstance(p, dict))
            query, history = str(content or ""), msgs[:-1]
        else:
            return self.send(404, {"error": {"message": "not found"}})
        if not query.strip():
            return self.send(400, {"error": {"message": "empty query"}})
        if not rate_ok(khash, user.get("per_hour", 0)):
            return self.send(429, {"error": {"message": "too many requests for this key; try again later"}})
        t0 = time.time()
        try:
            answer, steps = run_agent(cfg, user, query, history)
            code = 200
        except Busy:
            return self.send(503, {"error": {"message": "the phone is busy with other requests; try again soon"}})
        except Exception as e:
            answer, steps, code = f"error: {e}", [], 502
        secs = round(time.time() - t0, 1)
        audit({"ts": dt.datetime.now().isoformat(timespec="seconds"), "who": user.get("name"), "path": self.path,
               "query": query[:300], "tools": [s["tool"] for s in steps], "code": code, "seconds": secs})
        if code != 200:
            return self.send(code, {"error": {"message": answer}})
        if self.path == "/v1/agent":
            return self.send(200, {"answer": answer, "steps": steps, "seconds": secs})
        msg = {"role": "assistant", "content": answer}
        if body.get("stream"):
            chunk = {"id": "agent", "object": "chat.completion.chunk", "model": "phone-agent",
                     "choices": [{"index": 0, "delta": msg, "finish_reason": "stop"}]}
            data = f"data: {json.dumps(chunk, ensure_ascii=False)}\n\ndata: [DONE]\n\n".encode()
            return self.send(200, data, "text/event-stream")
        self.send(200, {"id": "agent", "object": "chat.completion", "model": "phone-agent", "agent_steps": steps,
                        "choices": [{"index": 0, "message": msg, "finish_reason": "stop"}]})


# ---------------------------------------------------------------- command line

def main(argv):
    cfg = load_config()
    cmd = argv[0] if argv else "serve"
    if cmd == "serve":
        SANDBOX.mkdir(exist_ok=True)
        SCRIPTS.mkdir(exist_ok=True)
        srv = ThreadingHTTPServer((cfg["host"], cfg["port"]), Handler)
        print(f"phone agent on {cfg['host']}:{cfg['port']}, {len(cfg['keys'])} key(s)", flush=True)
        srv.serve_forever()
    elif cmd == "add-key":
        if len(argv) < 2:
            sys.exit("usage: agent.py add-key NAME [--tools all|guest|tool1,tool2] [--per-hour N]")
        name, opts = argv[1], dict(zip(argv[2::2], argv[3::2]))
        tools = opts.get("--tools", "guest")
        tools = tools if tools in ("all", "guest") else [t for t in tools.split(",") if t in TOOLS]
        per_hour = int(opts.get("--per-hour", 0 if tools == "all" else 30))
        if any(v["name"] == name for v in cfg["keys"].values()):
            sys.exit(f"a key named {name} exists; remove-key it first")
        key = "pa-" + secrets.token_urlsafe(24)
        cfg["keys"][key_hash(key)] = {"name": name, "tools": tools, "per_hour": per_hour,
                                      "created": dt.date.today().isoformat()}
        save_config(cfg)
        print(key)
    elif cmd == "list-keys":
        for v in cfg["keys"].values():
            print(f"{v['name']:<16} tools={v['tools'] if isinstance(v['tools'], str) else ','.join(v['tools'])}"
                  f"  per_hour={v.get('per_hour') or 'unlimited'}  created={v.get('created', '?')}")
    elif cmd == "remove-key":
        before = len(cfg["keys"])
        cfg["keys"] = {h: v for h, v in cfg["keys"].items() if v["name"] != (argv[1] if len(argv) > 1 else "")}
        save_config(cfg)
        print("removed" if len(cfg["keys"]) < before else "no such key")
    elif cmd == "ask":
        answer, steps = run_agent(cfg, {"name": "local", "tools": "all"}, " ".join(argv[1:]))
        for s in steps:
            print(f"[{s['tool']}({json.dumps(s['args'])}) -> {s['result'][:200]}]")
        print(answer)
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main(sys.argv[1:])
