"""tune.toml: load, apply a profile and --set overrides, and turn it into a llama-server command line."""
import copy
import json
import tomllib

from .common import ROOT, TUNE, rel, sha

DEFAULTS = {  # used when tune.toml is missing a value, so an old or trimmed file still works
    "runtime": {"profile": "", "power_profile": "", "fail_if_on_battery": False, "live_stats": "auto"},
    "model": {"path": "models/Qwen3.5-4B-Q4_K_M.gguf", "alias": "briefer", "chat_template": ""},
    "server": {"backend": "local", "bin": "bin/llama.cpp/current/llama-server", "host": "127.0.0.1", "port": 8081, "ctx": 32768,
               "parallel": 1, "device": "none", "gpu_layers": -1, "threads": 4, "threads_batch": 4,
               "batch": 2048, "ubatch": 256, "flash_attn": "on", "cache_type_k": "q8_0", "cache_type_v": "q8_0",
               "mlock": False, "mmap": True, "numa": "", "cpu_mask": "", "prio": 0, "poll": 50,
               "cache_ram": 1024, "ctx_checkpoints": -1, "reasoning": "off", "metrics": True,
               "start_timeout": 180, "extra_args": []},
    "phone": {"serial": "", "dir": "/data/local/tmp/llm", "bin": "bin/llama.cpp/android-current/llama-server",
              "port": 8080},
    "remote": {"url": "", "api_key_cmd": "", "ssh_host": "", "slot_dir": "llm/slots"},
    "agent": {"url": "http://10.20.2.98:8090", "key_cmd": "ssh phone cat .agent-key", "ssh_host": "phone"},
    "sampling": {"temperature": 0, "top_k": 20, "top_p": 0.8, "min_p": 0},
    "stage": {
        "map": {"prompt": "prompts/map_email.txt", "note_prompt": "prompts/map_note.txt",
                "schema": "schemas/digest.json", "grammar": "", "note_grammar": "", "max_tokens": 200,
                "note_max_tokens": 400, "sampling": {}},
        "reduce": {"llm_dedupe": True, "prompt": "prompts/reduce_dedupe.txt", "schema": "schemas/dedupe.json",
                   "grammar": "", "max_tokens": 80, "guard": "flag", "fyi_senders": 6, "sampling": {}},
        "chat": {"context": "plain", "prompt": "prompts/chat.txt", "notes_prompt": "prompts/chat_notes.txt",
                 "plain_prompt": "prompts/chat_plain.txt", "max_tokens": 700, "sampling": {"temperature": 0.3}},
    },
    "bench": {"models": ["models/Qwen3.5-4B-Q4_K_M.gguf"], "threads": [4], "ubatch": [256], "n_prompt": 512,
              "n_gen": 128, "repetitions": 2},
    "profiles": {},
}


def merge(base, over):
    out = copy.deepcopy(base)
    for k, v in over.items():
        out[k] = merge(out[k], v) if isinstance(v, dict) and isinstance(out.get(k), dict) else copy.deepcopy(v)
    return out


def parse_value(text):
    try:
        return tomllib.loads(f"v = {text}")["v"]
    except tomllib.TOMLDecodeError:
        return text  # bare words are strings: --set model.path=models/x.gguf


def set_key(tree, dotted, value):
    keys = dotted.split(".")
    node = tree
    for k in keys[:-1]:
        node = node.setdefault(k, {})
        if not isinstance(node, dict):
            raise SystemExit(f"--set {dotted}: {k} is not a section")
    node[keys[-1]] = value


def overrides(sets):
    out = {}
    for item in sets or []:
        if "=" not in item:
            raise SystemExit(f"--set needs key=value, got {item!r}")
        k, v = item.split("=", 1)
        set_key(out, k.strip(), parse_value(v.strip()))
    return out


class Tune(dict):
    """The resolved config. `profile` and `sets` record how it was made (for runs.jsonl)."""

    profile = ""
    sets = ()

    def stage(self, name):
        return self["stage"].get(name, {})

    def sampling(self, stage):
        """Per-request fields: [sampling], then [stage.X].sampling. Empty lists mean 'server default'."""
        s = merge(self["sampling"], self.stage(stage).get("sampling", {}))
        return {k: v for k, v in s.items() if v not in ([], {}, "")}

    def text(self, stage, key="prompt"):
        return rel(self.stage(stage)[key]).read_text().strip()

    def schema(self, stage):
        return json.loads(rel(self.stage(stage)["schema"]).read_text())

    def grammar(self, stage, key="grammar"):
        """GBNF text for the stage's output, or None to fall back to its JSON schema."""
        path = self.stage(stage).get(key, "")
        return rel(path).read_text() if path else None

    def url(self):
        if self["server"]["backend"] == "remote":
            if not self["remote"]["url"]:
                raise SystemExit('[server] backend = "remote" needs [remote] url in tune.toml')
            return self["remote"]["url"].rstrip("/")
        return f"http://{self['server']['host']}:{self['server']['port']}"

    def model_name(self):
        return rel(self["model"]["path"]).name

    def launch_hash(self):
        return sha(json.dumps(server_argv(self)))

    def hash(self):
        return sha(json.dumps({k: v for k, v in self.items() if k != "profiles"}, sort_keys=True))


def load(profile=None, sets=None):
    user = tomllib.loads(TUNE.read_text()) if TUNE.exists() else {}
    t = merge(DEFAULTS, user)
    over = overrides(sets)
    name = profile if profile is not None else over.get("runtime", {}).get("profile", t["runtime"]["profile"])
    if name:
        if name not in t["profiles"]:
            raise SystemExit(f"No profile {name!r} in {TUNE}. Profiles: {', '.join(t['profiles']) or 'none'}")
        t = merge(t, t["profiles"][name])
    t = Tune(merge(t, over))
    t.profile, t.sets = name or "", tuple(sets or ())
    return t


def server_argv(t):
    """The llama-server command line. With [server] backend = "phone" it is the `adb shell` command that runs
    llama-server on the phone, with the phone's paths (loc_briefer/phone.py copies the files there).
    With "remote" brief starts nothing (the server runs on its own, e.g. the phone's ~/bin/start-llm): the list
    only names what brief expects there, so caches made against one server/model aren't used with another."""
    s, m = t["server"], t["model"]
    on_phone = s["backend"] == "phone"
    if s["backend"] not in ("local", "phone", "remote"):
        raise SystemExit(f'[server] backend must be "local", "phone" or "remote", not {s["backend"]!r}')
    if s["backend"] == "remote":
        return ["remote", t.url(), "-m", rel(m["path"]).name, "--alias", m["alias"], "-c", str(s["ctx"])]
    if on_phone:
        from . import phone
        files = phone.remote_files(t)
        exe, model = "./llama-server", files[rel(m["path"])]
        host, port, slots = "127.0.0.1", t["phone"]["port"], phone.remote(t, "slots")
        template = files.get(rel(m["chat_template"])) if m["chat_template"] else ""
    else:
        exe, model = str(rel(s["bin"])), str(rel(m["path"]))
        host, port, slots = s["host"], s["port"], str(ROOT / ".cache" / "slots")
        template = str(rel(m["chat_template"])) if m["chat_template"] else ""
    argv = [exe, "-m", model, "--alias", m["alias"],
            "--host", host, "--port", str(port), "--no-webui",
            "-c", str(s["ctx"]), "-np", str(s["parallel"]),
            "-t", str(s["threads"]), "-tb", str(s["threads_batch"]), "-b", str(s["batch"]), "-ub", str(s["ubatch"]),
            "-fa", str(s["flash_attn"]), "-ctk", s["cache_type_k"], "-ctv", s["cache_type_v"],
            "--prio", str(s["prio"]), "--poll", str(s["poll"]), "--cache-ram", str(s["cache_ram"]),
            "--reasoning", s["reasoning"], "--slot-save-path", slots]
    if s["device"]:
        argv += ["-dev", s["device"]]
    if s["gpu_layers"] >= 0:
        argv += ["-ngl", str(s["gpu_layers"])]
    if s["mlock"]:
        argv.append("--mlock")
    if not s["mmap"]:
        argv.append("--no-mmap")
    if s["numa"]:
        argv += ["--numa", s["numa"]]
    if s["cpu_mask"]:
        argv += ["-C", s["cpu_mask"]]
    if s["ctx_checkpoints"] >= 0:
        argv += ["--ctx-checkpoints", str(s["ctx_checkpoints"])]
    if s["metrics"]:
        argv.append("--metrics")
    if template:
        argv += ["--chat-template-file", template]
    argv += [str(a) for a in s["extra_args"]]
    return phone.wrap_argv(t, argv) if on_phone else argv


def show(t):
    import shlex
    lines = [f"# resolved from {TUNE}" + (f" + profile {t.profile!r}" if t.profile else "")
             + (f" + {len(t.sets)} --set" if t.sets else "") + f"   (config hash {t.hash()})"]

    def dump(prefix, node):
        scalars = {k: v for k, v in node.items() if not isinstance(v, dict)}
        if scalars or not prefix:
            lines.append(f"\n[{prefix}]" if prefix else "")
            lines.extend(f"{k} = {json.dumps(v, ensure_ascii=False)}" for k, v in scalars.items())
        for k, v in node.items():
            if isinstance(v, dict) and k != "profiles":
                dump(f"{prefix}.{k}" if prefix else k, v)

    dump("", {k: v for k, v in t.items() if k != "profiles"})
    lines += ["", f"# profiles: {', '.join(t['profiles']) or 'none'}", ""]
    if t["server"]["backend"] == "remote":
        lines += [f"# llama-server: remote, at {t.url()} (not started by brief; expects model "
                  f"{t.model_name()}, ctx {t['server']['ctx']})"]
    else:
        lines += ["# llama-server command line:", " \\\n  ".join(shlex.quote(a) for a in server_argv(t))]
    return "\n".join(lines)
