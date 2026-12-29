"""Writes PHONE-BENCHMARKS.md from logs/device-bench/{pc,phone} (summarize.rows)."""
import datetime as dt
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from summarize import rows  # noqa: E402

P = Path.home() / "Work/backburner/briefbot"
D = P / "logs/device-bench"
import summarize  # noqa: E402
summarize.D = D
pc, ph = rows("pc"), rows("phone")

ORDER = ["Qwen3.5-0.8B", "LFM2.5-1.2B-Instruct", "Qwen3.5-2B", "gemma-4-E2B-it", "Qwen3.5-4B"]
QUANTS = ["Q4_0", "Q4_K_M", "Q8_0", "F16", "BF16"]
FILE_GB = {f.stem: f.stat().st_size / 1e9 for f in (P / "models").glob("*.gguf")}
NOT_TESTED = {  # model -> (file size GB, reason)
    "Qwen3.5-2B-BF16": (3.78, "larger than the phone's 32-bit address space (~3 GB usable per process) and its free RAM (~2.4 GB)"),
    "Qwen3.5-4B-Q8_0": (4.48, "larger than the 32-bit address space and free RAM"),
    "Qwen3.5-4B-BF16": (8.42, "larger than the 32-bit address space and free RAM (also more than half the PC's 15 GB)"),
    "gemma-4-E2B-it-Q4_K_M": (3.11, "larger than gemma-4-E2B-it-Q4_0, which already fails to load"),
    "gemma-4-E2B-it-Q8_0": (5.05, "larger than the 32-bit address space"),
    "gemma-4-E2B-it-BF16": (9.31, "larger than the 32-bit address space"),
}
WORKLOADS = [  # from logs/runs.jsonl (real runs of this briefer): new prompt tokens, generated tokens
    ("Daily refresh (2 new emails + dedupe)", 210 + 786, 10 + 5),
    ("One chat answer", 500, 320),
    ("First full digest (81 emails)", 8474 + 901, 1303 + 5),
]


def fmt(v, nd=1):
    return "–" if v is None else f"{v:.{nd}f}"


def secs(s):
    if s is None:
        return "–"
    s = int(round(s))
    return f"{s} s" if s < 90 else (f"{s / 60:.0f} min" if s < 5400 else f"{s / 3600:.1f} h")


def name_of(m):
    for base in ORDER:
        if m.startswith(base + "-"):
            return base, m[len(base) + 1:]
    return m, ""


def all_models():
    names = set(pc) | set(ph) | set(NOT_TESTED)
    key = lambda m: (ORDER.index(name_of(m)[0]) if name_of(m)[0] in ORDER else 99,
                     QUANTS.index(name_of(m)[1]) if name_of(m)[1] in QUANTS else 99)
    return sorted(names, key=key)


L = []
w = L.append
now = dt.datetime.now().strftime("%Y-%m-%d %H:%M")
w("# Phone vs PC: local LLM benchmarks\n")
w(f"Measured {now} with llama.cpp b13045 (`llama-bench`, prompt 128 tokens, generation 32 tokens). "
  "Raw results: `logs/device-bench/{pc,phone}/` (llama-bench JSON, stderr, peak memory, temperatures).\n")

w("## Devices\n")
w("| | Phone | PC |\n|---|---|---|")
w("| Device | Motorola moto g(6) (`ali`) | this laptop |")
w("| CPU | Snapdragon 450: 8× Cortex-A53 @ 1.8 GHz | Intel i7-10510U: 4 cores / 8 threads, AVX2 |")
w("| OS / ABI | Android 9, **32-bit only** (armv7l kernel, armeabi-v7a userspace) | Linux x86-64 |")
w("| RAM | 3.7 GB (≈2.4 GB free) | 15 GB |")
w("| llama.cpp build | own build for armeabi-v7a + NEON (`-march=armv8-a`), 8 threads | official x64 release, 4 threads |")
w("| Link to PC | USB 2.0 (adb, ~32 MB/s for copying models) | – |\n")

w("## Results\n")
w("Speeds in tokens/second (higher is better). **pp** = reading the prompt, **tg** = writing the answer. "
  "RAM = peak resident memory of the benchmark process. ×slower = PC speed ÷ phone speed.\n")
w("| Model | Quant | File | Phone pp | Phone tg | Phone RAM | PC pp | PC tg | PC RAM | pp ×slower | tg ×slower |")
w("|---|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|")
for m in all_models():
    base, q = name_of(m)
    a, b = ph.get(m), pc.get(m)
    size = FILE_GB.get(m) or (NOT_TESTED.get(m, (None,))[0])
    if a and a["status"] == "ok" and a["pp"]:
        ph_cells = [fmt(a["pp"]), fmt(a["tg"], 2), f"{a['rss_mb'] / 1024:.2f} GB" if a["rss_mb"] else "–"]
    elif a:
        ph_cells = ["**out of memory**" if "Out of memory" in (D / "phone" / f"{m}.err").read_text(errors="replace")
                    else f"**{a['status']}**", "–", "–"]
    elif m in NOT_TESTED:
        ph_cells = ["**can't load**", "–", "–"]
    else:
        ph_cells = ["not run", "–", "–"]
    pc_cells = ([fmt(b["pp"]), fmt(b["tg"], 2), f"{b['rss_mb'] / 1024:.2f} GB"] if b and b["pp"]
                else ["not run", "–", "–"])
    ratio = ["–", "–"]
    if a and b and a.get("pp") and b.get("pp"):
        ratio = [f"{b['pp'] / a['pp']:.0f}×", f"{b['tg'] / a['tg']:.0f}×"]
    q_label = q + (" (unquantized)" if q in ("F16", "BF16") else "")
    w(f"| {base} | {q_label} | {fmt(size, 2)} GB | " + " | ".join(ph_cells + pc_cells + ratio) + " |")
w("")

failed = [(m, r) for m, r in ph.items() if r["status"] != "ok" or not r["pp"]]
w("### Models the phone could not run\n")
w("The phone runs a 32-bit Android, so one process can address at most ~3 GB, shared with the program, its "
  "libraries and the compute buffers. In practice **the largest model that loads is ~2.0 GB** (Qwen3.5-2B-Q8_0, 2.01 GB, worked); "
  "everything from 2.34 GB up failed:\n")
for m, r in failed:
    w(f"- **{m}** ({FILE_GB.get(m, 0):.2f} GB): `mmap failed: Out of memory`.")
w("- Loading without mmap (`--load-mode none`) was tried for LFM2.5-1.2B-F16 and Qwen3.5-4B-Q4_0 and failed with "
  "`unable to allocate CPU buffer`: the limit is the address space, not the loading method.")
for m, (gb, why) in NOT_TESTED.items():
    w(f"- **{m}** ({gb:.2f} GB): not attempted, {why}.")
w("")

w("### Notes on the numbers\n")
w("- **Phone results vary run to run** (other apps, thermals, CPU governor). Qwen3.5-0.8B-Q4_0 measured pp 15.9 / tg 3.9 "
  "in the main sweep and pp 17.8 / tg 5.8 in a re-run 20 minutes later (the table shows the re-run). Read differences under ~30% "
  "between phone rows as noise.")
w("- **Unquantized (BF16/F16) is the worst choice on the phone**: its 32-bit ARM cores have no BF16 arithmetic, so Qwen3.5-0.8B-BF16 "
  "ran at 1.8 / 1.0 tok/s, 9× slower than its Q8_0 at prompt reading. On the PC, BF16 is only ~1.3–2.6× slower than Q4/Q8.")
w("- **Q8_0 costs nothing in prompt speed on the phone** (Qwen3.5-0.8B: 16.1 vs 15–18 tok/s for Q4) while being near-lossless, "
  "so it is the best quantization there. On the PC, Q4_K_M is fastest for prompts.")
w("- The first phone sweep used a build without large-file support, so every GGUF over 2 GiB failed with `failed to read magic`; "
  "those models were re-run with the fixed build (`-D_FILE_OFFSET_BITS=64`) and then failed for the memory reason above. "
  "First-build logs: `logs/device-bench/phone/first-build/`.")
w("")
w("## What this means for the briefer\n")
w("Estimated time for real workloads from `logs/runs.jsonl` (new prompt tokens ÷ pp + generated tokens ÷ tg). "
  "The estimate matches the PC's recorded runs: the first full digest with Qwen3.5-4B Q4_K_M predicts 459 s, "
  "the log says 467 s. Long prompts read somewhat slower than the 128-token test, so treat phone figures as a lower bound.\n")
cands = [m for m in all_models() if ph.get(m, {}).get("pp")]
w("| Model | Device | " + " | ".join(x[0] for x in WORKLOADS) + " |")
w("|---|---|" + "--:|" * len(WORKLOADS))
for m in ["Qwen3.5-4B-Q4_K_M"] + cands:
    for dev, res in (("PC", pc), ("Phone", ph)):
        r = res.get(m)
        if not r or not r.get("pp"):
            continue
        w(f"| {m} | {dev} | " + " | ".join(secs(p / r["pp"] + g / r["tg"]) for _, p, g in WORKLOADS) + " |")
w("")

temps = [(m, r["temp_before"], r["temp_after"], r["seconds"]) for m, r in ph.items() if r["temp_after"] and r["pp"]]
if temps:
    w("## Phone temperature and run time\n")
    w("Hottest thermal zone before/after each benchmark (20 s pause between runs), and wall time for the whole run "
      "(load + 2 repetitions of pp128 and tg32).\n")
    w("| Model | Before | After | Run time |\n|---|--:|--:|--:|")
    for m, t0, t1, s in temps:
        w(f"| {m} | {t0:.0f} °C | {t1:.0f} °C | {secs(s)} |")
    w("")

w("## Recommendation\n")
w("- **The PC is faster on every model the phone can run: 10–15× at reading prompts and 4–6× at writing (70× / 11× for unquantized BF16).** The phone can't run the briefer's default "
  "Qwen3.5-4B at all, so moving work to the phone means a smaller model and slower runs. Use it to keep the laptop's CPU, RAM and "
  "fans free (e.g. an unattended nightly refresh), not for speed.")
w("- Best model on the phone: **Qwen3.5-0.8B-Q8_0** (the `phone` profile). A daily refresh takes about a minute and a chat answer about "
  "2 minutes. Qwen3.5-2B-Q4_0 is the largest sensible choice: smarter but about 2× slower. Check quality with "
  "`brief eval --profile phone` before relying on it: 0.8B is much weaker than the 4B at extraction.")
w("- Keep the phone on the charger and preferably idle; it throttles and other apps slow it down.\n")
w("## Using the phone from the briefer\n")
w("```\nbrief refresh --profile phone        # one run on the phone\nbrief chat --profile phone\n"
  "brief config show --profile phone    # shows the adb command that starts llama-server on the phone\n```\n")
w("To make it the default, set `runtime.profile = \"phone\"` in `tune.toml`. Settings live in `[phone]` "
  "(serial, folder on the phone, ports) and `[profiles.phone]`. On first use brief copies the 32-bit llama-server and the model to "
  "`/data/local/tmp/llm` on the phone (only when missing or changed), forwards 127.0.0.1:8081 to the phone over USB, and stops "
  "the server on the phone afterwards. Saved assistant caches are mirrored to `.cache/slots/`. Phone build details: "
  "`bin/llama.cpp/android-armv7-b13045/BUILD.txt`.\n")

open(P / "PHONE-BENCHMARKS.md", "w").write("\n".join(L) + "\n")
print(P / "PHONE-BENCHMARKS.md")
