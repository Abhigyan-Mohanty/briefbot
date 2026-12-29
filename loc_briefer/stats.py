"""Live stats in the terminal, CPU/thermal readings from /sys, power profile switching, logs/runs.jsonl."""
import json
import os
import subprocess
import sys
import threading
import time
from pathlib import Path

from . import common
from .common import RUNS, log, now_local


# ---------------------------------------------------------------- system readings

def cpu_ghz():
    cur, top = [], []
    for d in Path("/sys/devices/system/cpu").glob("cpu[0-9]*/cpufreq"):
        try:
            cur.append(int((d / "scaling_cur_freq").read_text()))
            top.append(int((d / "cpuinfo_max_freq").read_text()))
        except (OSError, ValueError):
            pass
    if not cur:
        return None, None
    return sum(cur) / len(cur) / 1e6, max(top) / 1e6


def cpu_temp():
    for z in Path("/sys/class/thermal").glob("thermal_zone*"):
        try:
            if (z / "type").read_text().strip() == "x86_pkg_temp":
                return int((z / "temp").read_text()) / 1000
        except (OSError, ValueError):
            pass
    return None


def server_pid(port):
    """PID of the llama-server listening on `port` (we may not have started it ourselves)."""
    for p in Path("/proc").glob("[0-9]*"):
        try:
            cmd = (p / "cmdline").read_bytes().split(b"\0")
        except OSError:
            continue
        if cmd and cmd[0].endswith(b"llama-server") and str(port).encode() in cmd:
            return int(p.name)
    return None


def rss_gb(pid):
    try:
        for line in Path(f"/proc/{pid}/status").read_text().splitlines():
            if line.startswith("VmRSS:"):
                return int(line.split()[1]) / 1e6
    except (OSError, TypeError):
        pass
    return None


def on_battery():
    for ps in Path("/sys/class/power_supply").glob("*"):
        try:
            if (ps / "type").read_text().strip() == "Mains":
                return (ps / "online").read_text().strip() == "0"
        except OSError:
            pass
    return False


class PowerProfile:
    """Switch to e.g. `performance` for the duration of a run and restore the previous profile afterwards."""

    def __init__(self, want):
        self.want, self.before = want, None

    def __enter__(self):
        if not self.want:
            return self
        try:
            self.before = subprocess.run(["powerprofilesctl", "get"], capture_output=True, text=True,
                                         timeout=5).stdout.strip()
            if self.before and self.before != self.want:
                subprocess.run(["powerprofilesctl", "set", self.want], capture_output=True, timeout=5, check=True)
                log(f"power profile: {self.before} -> {self.want} (restored afterwards)")
            else:
                self.before = None
        except Exception as e:
            log(f"power profile not changed ({e})")
            self.before = None
        return self

    def __exit__(self, *exc):
        if self.before:
            subprocess.run(["powerprofilesctl", "set", self.before], capture_output=True, timeout=5)

    def current(self):
        try:
            return subprocess.run(["powerprofilesctl", "get"], capture_output=True, text=True, timeout=5).stdout.strip()
        except Exception:
            return "?"


# ---------------------------------------------------------------- live panel

def bar(done, total, width=16):
    f = 0 if not total else min(width, int(width * done / total))
    return "█" * f + "░" * (width - f)


class Live:
    """A few status lines redrawn in place on stderr (mode 'panel'), one '\\r' line ('plain'), or nothing.
    Also accumulates per-stage token counts and timings for runs.jsonl."""

    def __init__(self, tune, mode=None):
        mode = mode or tune["runtime"]["live_stats"]
        if mode == "auto":
            mode = "panel" if sys.stderr.isatty() else "off"
        self.mode, self.tune = mode, tune
        self.port = tune["server"]["port"]
        self.ctx = tune["server"]["ctx"]
        self.stage, self.step, self.steps = "", 0, 0
        self.req = {}
        self.totals = {}
        self.drawn = 0
        self.last = 0
        self.lock = threading.RLock()
        self.pid = None
        self.power = ""
        self.t0 = time.time()
        if self.mode != "off":
            common.set_log_hook(self.print)

    # stage bookkeeping
    def begin(self, stage, steps=0):
        with self.lock:
            self.stage, self.step, self.steps = stage, 0, steps
            self.totals.setdefault(stage, {"calls": 0, "prompt_tokens": 0, "cached_tokens": 0, "prompt_ms": 0.0,
                                           "gen_tokens": 0, "gen_ms": 0.0, "wall_s": 0.0})
            self.stage_t0 = time.time()

    def end(self):
        with self.lock:
            if self.stage in self.totals:
                self.totals[self.stage]["wall_s"] += round(time.time() - self.stage_t0, 2)
            self.clear()

    def next(self, label=""):
        with self.lock:
            self.step += 1
            self.label = label
            self.req = {"total": 0, "processed": 0, "cache": 0, "pp_ms": 0, "gen": 0, "gen_t0": None,
                        "gen_tps": 0.0}
            self.draw(force=True)

    # streaming updates from llm.request
    def progress(self, p):
        with self.lock:
            self.req.update(total=p.get("total", 0), processed=p.get("processed", 0), cache=p.get("cache", 0),
                            pp_ms=p.get("time_ms", 0))
            self.draw()

    def token(self, timings=None):
        with self.lock:
            r = self.req
            if r.get("gen_t0") is None:
                r["gen_t0"] = time.time()
            r["gen"] = (timings or {}).get("predicted_n", r.get("gen", 0) + 1)
            if timings and timings.get("predicted_per_second"):
                r["gen_tps"] = timings["predicted_per_second"]
            self.draw()

    def done(self, timings):
        """Final timings of one request (llama-server's `timings` object)."""
        with self.lock:
            t = self.totals.setdefault(self.stage or "?", {"calls": 0, "prompt_tokens": 0, "cached_tokens": 0,
                                                           "prompt_ms": 0.0, "gen_tokens": 0, "gen_ms": 0.0,
                                                           "wall_s": 0.0})
            t["calls"] += 1
            t["prompt_tokens"] += timings.get("prompt_n", 0)
            t["cached_tokens"] += timings.get("cache_n", 0)
            t["prompt_ms"] += round(timings.get("prompt_ms", 0), 1)
            t["gen_tokens"] += timings.get("predicted_n", 0)
            t["gen_ms"] += round(timings.get("predicted_ms", 0), 1)

    # drawing
    def lines(self):
        r, tn = self.req, self.tune
        ghz, top = cpu_ghz()
        temp = cpu_temp()
        if self.pid is None:
            self.pid = server_pid(self.port)
        rss = rss_gb(self.pid)
        head = (f" stage: {self.stage} {self.step}/{self.steps}" if self.steps else f" stage: {self.stage}")
        head += f" {getattr(self, 'label', '')}"[:40]
        head += f"   model: {tn.model_name()}   profile: {tn.profile or '-'}   power: {self.power or '-'}"
        done_new = max(0, r.get("processed", 0) - r.get("cache", 0))
        pps = done_new / (r["pp_ms"] / 1000) if r.get("pp_ms") else 0
        left = max(0, r.get("total", 0) - r.get("processed", 0))
        eta = f"ETA {left / pps:.0f} s" if pps and left else ""
        pre = (f" prefill  {bar(r.get('processed', 0), r.get('total', 0))}  {r.get('processed', 0):,} / "
               f"{r.get('total', 0):,} tok   {pps:5.1f} tok/s   {eta}   cache reused {r.get('cache', 0):,} tok")
        gtps = r.get("gen_tps") or (r["gen"] / (time.time() - r["gen_t0"]) if r.get("gen_t0") and r.get("gen") else 0)
        gen = f" generate  {r.get('gen', 0)} tok   {gtps:4.1f} tok/s"
        hot = temp is not None and temp >= 90 or (ghz and top and ghz < 0.5 * top)
        used = r.get("total", 0) + r.get("gen", 0)
        sysl = (f" cpu {ghz:.1f} GHz" if ghz else " cpu ?") + (f"  {temp:.0f} °C" if temp is not None else "") \
            + ("  ⚠ throttling" if hot else "") + (f"     ram {rss:.1f} GB (rss)" if rss else "") \
            + f"     ctx {used:,} / {self.ctx:,}     {time.time() - self.t0:.0f}s"
        return [head, pre, gen, sysl]

    def draw(self, force=False):
        if self.mode == "off" or (not force and time.time() - self.last < 0.25):
            return
        self.last = time.time()
        ls = self.lines()
        if self.mode == "plain":
            r = self.req
            sys.stderr.write(f"\r\033[K[{self.stage} {self.step}/{self.steps}] prefill {r.get('processed', 0)}/"
                             f"{r.get('total', 0)}  gen {r.get('gen', 0)}  {ls[3].strip()}"[:200])
            self.drawn = 1
        else:
            width = os.get_terminal_size(sys.stderr.fileno()).columns if sys.stderr.isatty() else 200
            out = ("\033[F" * (self.drawn - 1) + "\r" if self.drawn else "") + "\033[J"
            out += "\n".join(l[:width - 1] for l in ls)
            sys.stderr.write(out)
            self.drawn = len(ls)
        sys.stderr.flush()

    def clear(self):
        if self.drawn:
            up = "\033[F" * (self.drawn - 1) if self.mode == "panel" else ""
            sys.stderr.write(up + "\r\033[J")
            sys.stderr.flush()
            self.drawn = 0

    def print(self, msg):
        with self.lock:
            self.clear()
            print(msg, file=sys.stderr, flush=True)
            if self.req:
                self.draw(force=True)

    def close(self):
        with self.lock:
            self.clear()
            common.set_log_hook(None)

    def summary(self):
        out = []
        for stage, t in self.totals.items():
            if not t["calls"]:
                continue
            pps = t["prompt_tokens"] / (t["prompt_ms"] / 1000) if t["prompt_ms"] else 0
            gps = t["gen_tokens"] / (t["gen_ms"] / 1000) if t["gen_ms"] else 0
            out.append(f"{stage}: {t['calls']} calls, read {t['prompt_tokens']:,} tok ({pps:.1f} tok/s, "
                       f"{t['cached_tokens']:,} from cache), wrote {t['gen_tokens']:,} tok ({gps:.1f} tok/s), "
                       f"{t['wall_s']:.0f}s")
        return out


def record_run(cmd, tune, live, extra=None):
    """Append one line to logs/runs.jsonl, so tuning changes can be compared over time."""
    RUNS.parent.mkdir(exist_ok=True)
    row = {"ts": now_local().isoformat(), "cmd": cmd, "profile": tune.profile, "sets": list(tune.sets),
           "config_hash": tune.hash(), "launch_hash": tune.launch_hash(), "model": tune.model_name(),
           "threads": tune["server"]["threads"], "ubatch": tune["server"]["ubatch"],
           "power": live.power if live else "", "temp_c": cpu_temp(),
           "total_s": round(time.time() - live.t0, 1) if live else None,
           "stages": live.totals if live else {}, **(extra or {})}
    with open(RUNS, "a") as f:
        f.write(json.dumps(row) + "\n")
