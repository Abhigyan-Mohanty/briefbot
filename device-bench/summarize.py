"""Reads logs/device-bench/{pc,phone} and prints one row per (device, model): pp/tg t/s, peak RSS, status."""
import json
import re
import sys
from pathlib import Path

D = Path(sys.argv[1]) if len(sys.argv) > 1 else None


def rows(dev):
    out = {}
    for meta in sorted((D / dev).glob("*.meta" if dev == "phone" else "*.time")):
        m = meta.stem
        r = {"model": m, "pp": None, "tg": None, "pp_sd": None, "tg_sd": None, "rss_mb": None, "status": "ok",
             "seconds": None, "temp_before": None, "temp_after": None, "size_gb": None, "params_b": None, "err": ""}
        txt = meta.read_text()
        if dev == "phone":
            kv = dict(line.split(" ", 1) for line in txt.splitlines() if " " in line)
            r["rss_mb"] = int(kv.get("peak_rss_kb", 0)) / 1024 or None
            r["seconds"] = int(kv.get("seconds", 0))
            r["temp_before"] = int(kv.get("temp_before", 0)) / 1000
            r["temp_after"] = int(kv.get("temp_after", 0)) / 1000
            if "timeout" in txt:
                r["status"] = "timeout"
            elif kv.get("exit", "0") != "0":
                r["status"] = f"failed (exit {kv['exit']})"
        else:
            g = re.search(r"Maximum resident set size \(kbytes\): (\d+)", txt)
            r["rss_mb"] = int(g.group(1)) / 1024 if g else None
            g = re.search(r"Elapsed \(wall clock\) time.*: (\S+)", txt)
            r["seconds"] = g.group(1) if g else None
            g = re.search(r"Exit status: (\d+)", txt)
            if g and g.group(1) != "0":
                r["status"] = f"failed (exit {g.group(1)})"
        try:
            for b in json.loads((D / dev / f"{m}.json").read_text() or "[]"):
                key = "pp" if b["n_gen"] == 0 else "tg"
                r[key], r[key + "_sd"] = b["avg_ts"], b["stddev_ts"]
                r["size_gb"], r["params_b"] = b["model_size"] / 1e9, b["model_n_params"] / 1e9
        except (OSError, ValueError):
            pass
        err = D / dev / f"{m}.err"
        if err.exists():
            lines = [l for l in err.read_text(errors="replace").splitlines()
                     if re.search(r"error|fail|cannot|unable|out of memory|Killed", l, re.I)]
            r["err"] = lines[-1].strip()[:160] if lines else ""
        if r["status"] == "ok" and r["pp"] is None:
            r["status"] = "failed"
        out[m] = r
    return out


if __name__ == "__main__":
    for dev in ("pc", "phone"):
        print(f"== {dev}")
        for m, r in rows(dev).items():
            f = lambda v: f"{v:7.2f}" if isinstance(v, float) else f"{'-':>7}"
            print(f"{m:32} pp {f(r['pp'])}  tg {f(r['tg'])}  rss {f(r['rss_mb'])} MB  {r['status']}  {r['err']}")
