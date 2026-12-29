"""`brief bench`: a llama-bench sweep (models x threads x ubatch) with the launch settings from tune.toml."""
import json
import os
import subprocess
import sys

from .common import LOGS, now_local, rel
from .stats import PowerProfile, cpu_temp, on_battery


def bench_argv(tune):
    b, s = tune["bench"], tune["server"]
    exe = rel(s["bin"]).with_name("llama-bench")
    argv = [str(exe)]
    for m in b["models"]:
        argv += ["-m", str(rel(m))]
    argv += ["-t", ",".join(map(str, b["threads"])), "-ub", ",".join(map(str, b["ubatch"])),
             "-p", str(b["n_prompt"]), "-n", str(b["n_gen"]), "-r", str(b["repetitions"]),
             "-fa", str(s["flash_attn"]), "-ctk", s["cache_type_k"], "-ctv", s["cache_type_v"],
             "--prio", str(s["prio"]), "-o", "jsonl"]
    if s["device"]:
        argv += ["-dev", s["device"]]
    return argv


def run(tune, dry=False):
    argv = bench_argv(tune)
    missing = [m for m in tune["bench"]["models"] if not rel(m).exists()]
    if missing:
        sys.exit(f"Models not found: {', '.join(missing)}")
    n = len(tune["bench"]["models"]) * len(tune["bench"]["threads"]) * len(tune["bench"]["ubatch"])
    print(f"{n} configurations x {tune['bench']['repetitions']} repetitions; this takes a while.\n  " + " ".join(argv))
    if dry:
        return
    if on_battery():
        print("⚠ on battery: numbers will be much lower than on AC power")
    env = dict(os.environ, LD_LIBRARY_PATH=f"{os.path.dirname(argv[0])}:{os.environ.get('LD_LIBRARY_PATH', '')}")
    rows = []
    with PowerProfile(tune["runtime"]["power_profile"]) as pp:
        power = pp.current()
        proc = subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, env=env)
        for line in proc.stdout:
            try:
                r = json.loads(line)
            except ValueError:
                continue
            rows.append(r)
            kind = "prefill" if r.get("n_prompt") else "generate"
            print(f"  {os.path.basename(r.get('model_filename', '?')):<38} t={r.get('n_threads')} "
                  f"ub={r.get('n_ubatch')} {kind:<8} {r.get('avg_ts', 0):7.1f} ± {r.get('stddev_ts', 0):.1f} tok/s"
                  f"   ({cpu_temp() or 0:.0f} °C)", flush=True)
        proc.wait()
    if not rows:
        sys.exit("llama-bench produced no results (try running the command above by hand).")
    LOGS.mkdir(exist_ok=True)
    with open(LOGS / "bench.jsonl", "a") as f:
        for r in rows:
            f.write(json.dumps({"ts": now_local().isoformat(), "power": power, **r}) + "\n")
    table = {}
    for r in rows:
        k = (os.path.basename(r.get("model_filename", "?")), r.get("n_threads"), r.get("n_ubatch"))
        table.setdefault(k, {})["pp" if r.get("n_prompt") else "tg"] = r.get("avg_ts", 0)
    print("\n| model | threads | ubatch | prefill tok/s | generate tok/s | 5k-token prompt |\n|---|---|---|---|---|---|")
    for (m, t, ub), v in sorted(table.items(), key=lambda kv: -kv[1].get("pp", 0)):
        pp_ = v.get("pp", 0)
        print(f"| {m} | {t} | {ub} | {pp_:.1f} | {v.get('tg', 0):.1f} | {5000 / pp_:.0f} s |" if pp_ else
              f"| {m} | {t} | {ub} | - | {v.get('tg', 0):.1f} | - |")
    print(f"\nSaved to {LOGS / 'bench.jsonl'}. Put the winner in tune.toml ([model] path, [server] threads/ubatch).")
