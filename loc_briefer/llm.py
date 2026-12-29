"""The LLM layer: llama-server on 127.0.0.1 (started from tune.toml, restarted when launch flags change)
and a small streaming client that reports prompt progress and timings to the live stats panel.
With [server] backend = "remote" the server runs elsewhere (the phone over Wi-Fi): brief only checks that it
answers and serves the expected model, and sends the API key with every request."""
import fcntl
import http.client
import json
import os
import posixpath
import signal
import socket
import subprocess
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

from . import phone
from .common import CACHE_DIR, LOGS, log
from .tune import server_argv

STATE = CACHE_DIR / "llm-server.json"  # pid + launch hash of the server we started
_keys = {}  # api_key_cmd -> key, fetched once per process


def remote(tune):
    return tune["server"]["backend"] == "remote"


def api_key(tune):
    """The remote server's API key: $BRIEF_LLM_API_KEY, else the output of [remote] api_key_cmd."""
    if os.environ.get("BRIEF_LLM_API_KEY"):
        return os.environ["BRIEF_LLM_API_KEY"]
    cmd = tune["remote"]["api_key_cmd"]
    if not cmd:
        return ""
    if cmd not in _keys:
        try:
            # stdin=DEVNULL: ssh would otherwise read (and swallow) what you type into `brief chat`
            r = subprocess.run(cmd, shell=True, capture_output=True, text=True, timeout=30, stdin=subprocess.DEVNULL)
        except subprocess.TimeoutExpired:
            raise RuntimeError(f"[remote] api_key_cmd timed out: {cmd}") from None
        if r.returncode != 0 or not r.stdout.strip():
            raise RuntimeError(f"[remote] api_key_cmd failed ({cmd}): {(r.stderr or r.stdout).strip() or 'no output'}")
        _keys[cmd] = r.stdout.strip()
    return _keys[cmd]


def headers(tune):
    h = {"Content-Type": "application/json"}
    if remote(tune) and (key := api_key(tune)):
        h["Authorization"] = f"Bearer {key}"
    return h


def check_remote(tune):
    """The remote server must answer and serve the model tune.toml names (else caches and prompts tuned for one
    model would be used with another)."""
    if not server_up(tune):
        raise RuntimeError(f"the LLM at {tune.url()} is not reachable. Is the phone on the same Wi-Fi with its "
                           "server running? Restart it: ssh phone bin/llm-stop; ssh phone sh .termux/boot/10-llm")
    try:
        with urllib.request.urlopen(urllib.request.Request(tune.url() + "/props", headers=headers(tune)),
                                    timeout=10) as r:
            props = json.load(r)
    except urllib.error.HTTPError as e:
        if e.code == 401:
            raise RuntimeError(f"the LLM at {tune.url()} refused the API key ([remote] api_key_cmd)") from None
        raise
    have = posixpath.basename(props.get("model_path", ""))
    if have and have != tune.model_name():
        raise RuntimeError(f"the LLM at {tune.url()} serves {have}, but tune.toml expects {tune.model_name()}: "
                           "change model.path, or MODEL=... ~/bin/start-llm on the phone")
    n_ctx = props.get("default_generation_settings", {}).get("n_ctx")
    if n_ctx and n_ctx < tune["server"]["ctx"]:
        log(f"note: the remote server has a {n_ctx}-token context, tune.toml asks for {tune['server']['ctx']}")


def server_up(tune):
    try:
        with urllib.request.urlopen(tune.url() + "/health", timeout=2) as r:
            return r.status == 200
    except Exception:
        return False


def _state():
    try:
        return json.loads(STATE.read_text())
    except (OSError, ValueError):
        return {}


def _alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except (OSError, TypeError):
        return False


def stop_recorded():
    """Stop a llama-server started by an earlier brief process (e.g. launched with other flags)."""
    st = _state()
    if st.get("backend") == "phone":
        phone.kill_remote(serial=st.get("serial"))
    pid = st.get("pid")
    if pid and _alive(pid):
        try:
            os.killpg(pid, signal.SIGTERM)
        except OSError:
            os.kill(pid, signal.SIGTERM)
        for _ in range(60):
            if not _alive(pid):
                break
            time.sleep(0.5)


def start_server(tune, wait=True):
    """Start llama-server unless one with the same launch flags is running. Returns the process we started,
    if any. With wait=False it returns at once (loading takes a while): call wait_for_server before use."""
    if remote(tune):
        check_remote(tune)  # brief neither starts nor stops a remote server
        return None
    want = tune.launch_hash()
    if server_up(tune):
        st = _state()
        if st.get("hash") in (None, want) or not _alive(st.get("pid")):
            if st.get("hash") not in (None, want):
                log("a llama-server with other settings is running (not started by brief); using it as is")
            return None
        log("launch settings changed; restarting the model")
        stop_recorded()
    LOGS.mkdir(exist_ok=True)
    CACHE_DIR.mkdir(exist_ok=True)
    out = open(LOGS / "llm-server.log", "wb")
    argv = server_argv(tune)
    on_phone = tune["server"]["backend"] == "phone"
    if on_phone:
        phone.prepare(tune)  # copies binary/model if needed, forwards the port over USB
    env = dict(os.environ, LD_LIBRARY_PATH=f"{os.path.dirname(argv[0])}:{os.environ.get('LD_LIBRARY_PATH', '')}")
    # Own session: Ctrl+C (stopping an answer in `brief chat`) must not also kill the model, which would
    # make the next question wait for a reload. We stop it ourselves on exit (see stop_on_signals).
    proc = subprocess.Popen(argv, stdout=out, stderr=subprocess.STDOUT, start_new_session=True, env=env,
                            stdin=subprocess.DEVNULL)  # `adb shell` (phone backend) would read your typing
    proc.tune = tune
    STATE.write_text(json.dumps({"pid": proc.pid, "hash": want, "argv": argv, "backend": tune["server"]["backend"],
                                 "serial": tune["phone"]["serial"] if on_phone else ""}))
    if wait:
        wait_for_server(proc)
    return proc


def wait_for_server(proc):
    if proc is None:
        return
    for _ in range(int(proc.tune["server"]["start_timeout"])):
        if server_up(proc.tune):
            return
        if proc.poll() is not None:
            break
        time.sleep(1)
    stop_server(proc)
    raise RuntimeError(f"LLM server failed to start; see {LOGS / 'llm-server.log'}")


def stop_server(proc):
    if proc:
        proc.terminate()
        try:
            proc.wait(timeout=30)
        except subprocess.TimeoutExpired:
            proc.kill()
        if proc.tune["server"]["backend"] == "phone":
            phone.kill_remote(proc.tune)


def refresh_running():
    """True while `brief refresh` (e.g. the nightly job) holds the model: answers queue behind it."""
    try:
        with open(CACHE_DIR / "lock", "a") as f:
            fcntl.flock(f, fcntl.LOCK_SH | fcntl.LOCK_NB)
        return False
    except BlockingIOError:
        return True
    except OSError:
        return False


def llm_open(tune, path, payload, timeout=3600):
    """POST to llama-server, waiting out 503s (model still loading, or a server shutting down)."""
    for attempt in range(90):
        try:
            return urllib.request.urlopen(urllib.request.Request(
                tune.url() + path, data=json.dumps(payload).encode(), headers=headers(tune)),
                timeout=timeout)
        except urllib.error.HTTPError as e:
            if e.code != 503 or attempt == 89:
                try:  # llama-server explains a rejected request in the body: show that, not just "400"
                    detail = json.loads(e.read()).get("error", {}).get("message", "")
                except Exception:
                    detail = ""
                if detail:
                    raise RuntimeError(f"llama-server {e.code} on {path}: {detail}") from None
                raise
            time.sleep(1)
        except urllib.error.URLError:
            if attempt == 89:
                raise
            time.sleep(1)


def llm_post(tune, path, payload, timeout=3600):
    with llm_open(tune, path, payload, timeout) as r:
        return json.load(r)


def chat(tune, stage, messages, schema=None, live=None, echo=False, max_tokens=None, grammar=None):
    """One streamed chat request with the stage's sampling. Returns (text, timings).

    schema: a JSON schema the output is constrained to (llama.cpp turns it into a grammar), so small models
    can't produce malformed output; grammar: GBNF text, used instead of the schema. echo: print tokens as they arrive (chat). live: stats.Live."""
    payload = {"model": tune["model"]["alias"], "messages": messages, "stream": True,
               "return_progress": True, "timings_per_token": live is not None,
               "max_tokens": max_tokens or tune.stage(stage).get("max_tokens", 512), **tune.sampling(stage)}
    if grammar:  # a GBNF grammar wins over the schema (compact output: no whitespace tokens)
        payload["grammar"] = grammar
    elif schema:
        payload["response_format"] = {"type": "json_schema", "json_schema": {"name": stage, "schema": schema}}
    out, timings = [], {}
    try:
        with llm_open(tune, "/v1/chat/completions", payload) as r:
            for raw in r:
                line = raw.decode("utf-8", "replace").strip()
                if not line.startswith("data:") or line.endswith("[DONE]"):
                    continue
                ev = json.loads(line[5:])
                if "prompt_progress" in ev:
                    if live:
                        live.progress(ev["prompt_progress"])
                    continue
                timings = ev.get("timings") or timings
                for ch in ev.get("choices", []):
                    delta = (ch.get("delta") or {}).get("content") or ""
                    if delta:
                        out.append(delta)
                        if echo:
                            print(delta, end="", flush=True)
                        if live:
                            live.token(ev.get("timings"))
    except KeyboardInterrupt:
        if not echo:
            raise
        print(" [stopped]", end="")
    if echo:
        print()
    if live and timings:
        live.done(timings)
    return "".join(out), timings


def template_prefix(tune, system):
    """The chat-template text that every request with this system prompt starts with (system turn plus the
    user-turn header): the common prefix of two renders with different user messages. Model-agnostic."""
    a = llm_post(tune, "/apply-template", {"messages": [{"role": "system", "content": system},
                                                        {"role": "user", "content": "A1"}]})["prompt"]
    b = llm_post(tune, "/apply-template", {"messages": [{"role": "system", "content": system},
                                                        {"role": "user", "content": "B2"}]})["prompt"]
    n = 0
    while n < min(len(a), len(b)) and a[n] == b[n]:
        n += 1
    return a[:n]


class Cancelled(Exception):
    pass


def post_cancellable(tune, path, payload, cancel, timeout=3600):
    """llm_post that gives up as soon as `cancel` (a threading.Event) is set. Closing the connection makes
    llama-server drop the request, so the model is free for the next one at once."""
    u = urllib.parse.urlsplit(tune.url())
    for attempt in range(90):  # 503 = model still loading
        if cancel.is_set():
            raise Cancelled()
        conn = http.client.HTTPConnection(u.hostname, u.port or 80, timeout=timeout)
        done = threading.Event()

        def watch():
            while not done.is_set():
                if cancel.wait(0.2):
                    try:
                        if conn.sock:
                            conn.sock.shutdown(socket.SHUT_RDWR)
                    except OSError:
                        pass
                    return
        threading.Thread(target=watch, daemon=True).start()
        try:
            conn.request("POST", u.path.rstrip("/") + path, body=json.dumps(payload), headers=headers(tune))
            r = conn.getresponse()
            data = r.read()
        except (OSError, http.client.HTTPException):
            if cancel.is_set():
                raise Cancelled() from None
            raise
        finally:
            done.set()
            conn.close()
        if r.status == 503 and attempt < 89:
            time.sleep(1)
            continue
        if r.status != 200:
            raise RuntimeError(f"llama-server {r.status} on {path}: {data[:300].decode('utf-8', 'replace')}")
        return json.loads(data)


def warm_prefix(tune, text, cancel=None):
    """Read `text` into the cache and leave a checkpoint at its end. Hybrid models (Qwen3.5, LFM2) can only
    resume from checkpoints, which llama-server makes near the end of each request: so later requests that
    start with `text` only pay for what follows it. Returns the number of tokens actually read.
    cancel: a threading.Event that aborts the request (raises Cancelled)."""
    payload = {"prompt": text, "n_predict": 1, "temperature": 0, "cache_prompt": True}
    r = post_cancellable(tune, "/completion", payload, cancel) if cancel else llm_post(tune, "/completion", payload)
    return r.get("timings", {}).get("prompt_n", 0)
