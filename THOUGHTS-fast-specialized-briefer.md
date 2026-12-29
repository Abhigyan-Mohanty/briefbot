# Thoughts: a faster, specialized, fully tunable briefer

*Written 2026-12-09, before changing anything. Phases 1–3 were put in place later the same day: see §8.*

---

## 0. Fix this first: the move broke `brief` and tonight's run

This folder was moved from `~/Work/nownow/Loc_LM_Briefer` to `~/Work/Claude_Lab/Loc_LM_Briefer`
today (15:09). Two things still pointed at the old path:

| what | pointed to (old path) |
|---|---|
| `~/.local/bin/brief` (symlink) | `/home/abhigyan/Work/nownow/Loc_LM_Briefer/brief` |
| `~/.config/systemd/user/brief.service` `ExecStart` | `/home/abhigyan/Work/nownow/Loc_LM_Briefer/brief refresh` |

**Fixed 2026-12-09** (symlink and service re-pointed, verified with `brief status` and `brief fetch`).

---

## 1. What is actually slow (measured from `logs/llm-server.log`)

One small correction first. You're running **Qwen3.5-4B** (Q4_K_M), not an "E4B". "E4B/E2B" is Gemma's
naming. The setup is llama.cpp, CPU-only, on an i7-10510U (4 cores/8 threads, AVX2, no AVX-512/VNNI) with 15 GB RAM.

The last nightly refresh:

| phase | tokens | speed | time |
|---|---|---|---|
| reading the prompt (prefill) | 5,771 | 24.5 tok/s | **3 min 55 s** |
| writing the brief (generation) | 1,200 | 4.6 tok/s | **4 min 20 s** |
| total | | | **8 min 15 s** |

The log shows three things:

1. **Writing takes longer than reading.** Your complaint is the 5,000 tokens of reading, but more than
   half the time goes to writing the brief.
2. **The brief probably got cut off.** It generated exactly 1,200 tokens, which is `max_tokens` in
   `ask_llm()`. That means the model hit the limit instead of finishing. The last sections (From my notes or FYI)
   are likely truncated on busy weeks.
3. **Speed drops while it runs.** Prefill went from 33 to 22 to 16 tok/s across the chat warm-up. Part of
   that is longer context, but most of it looks like thermal or power throttling. The README already
   notes that `balance_power` on battery is 5x slower.

### Why tuning flags alone won't fix it

Prefill is limited by raw compute. A 4B model costs about 8 GFLOP per token, and 24.5 tok/s × 8 GFLOP ≈ **200 GFLOPS**.
This CPU peaks at about 250–300 GFLOPS (4 cores × AVX2 FMA at sustained laptop clocks). **You're already
at roughly 70% of what the hardware can do.** No thread, batch or cache flag will make it 5x faster.
Only four things can:

- **read fewer tokens** (do less work, or never redo work you've already done)
- **use fewer parameters per token** (a smaller model)
- **write fewer tokens** (generation speed is limited by memory bandwidth)
- **run on different hardware** (the MX330, see §4e; low expectations)

The current tuning in `start-llm.sh` (`-t 4`, `-ub 256`, flash-attn, q8 KV, CPU-only) is already good.

---

## 2. Recommendation in one paragraph

Don't start with fine-tuning. **First restructure the work so the model reads each email only once**,
using a per-email digest that is cached forever. Have the model write structured items, not prose, and let Python do
everything deterministic (dates, sorting, FYI/newsletters). That alone should take the nightly run from
about 8 minutes to well under 1, even on the current 4B model. **Then build a small evaluation set
from your own mail** and use it to pick a smaller model (about 1–2B) or fine-tune one. With a fast pipeline and
a real eval, "specialized" becomes something you can measure instead of a guess. In parallel, rebuild the
LLM layer as a CLI-only tool with one config file that exposes every knob and shows live stats.

---

## 3. The plan, ranked by impact per effort

### 3a. Do less work: incremental map → reduce (biggest win)

Today, every refresh re-reads the **whole week** of mail plus notes (about 5.8k tokens) and writes the whole
brief from scratch. Mail that arrived on Monday is re-read seven times.

Proposed instead:

```
new email ──► [MAP: digest]  ~300 tok in → ~40 tok out, once per email, cached by message hash
                 └► {kind, who, what, due/when (resolved date), action_for_me?, amount?, confidence}
notes     ──► [MAP: digest]  re-digested only when the file's hash changes

nightly   ──► [REDUCE]  this week's digests (~1k tok total) → brief items
             Python: sort "Coming up" by date, group by mailbox, render Markdown
             FYI / newsletters: rule-based, no LLM at all (BULK_SENDER already detects them)
```

- MAP prompts share one fixed system prefix, so llama.cpp's prefix cache (including the hybrid-model
  checkpoints) reuses it. Each email then costs only its own tokens.
- On a typical night only the ~10–30 new emails are digested. The reduce step reads about 1k tokens instead of 5.8k.
- The digest cache is also an ideal training set later (§5).
- Chat (`brief chat`) benefits too. Its context can be the digests plus retrieval of full text on
  demand, instead of a 5k+ token system prompt that has to be warmed and saved as 470 MB slot files.

### 3b. Write fewer tokens: structured output + Python rendering

- Constrain the model's output with llama-server's `json_schema` / GBNF grammar to a compact item list,
  for example `{"s":"action","d":"2026-12-11","src":"NCBS","t":"Pay hostel fee ₹4,500 (Accounts)"}`.
- Python renders the Markdown sections, headers, "Nothing.", mailbox brackets and date formatting.
  The model stops spending tokens on formatting, and the output cleanup in `ask_llm()` goes away.
- Expect about 40–60% fewer generated tokens, and the output can no longer be malformed.
- **Hallucination guard, nearly free:** after generation, check that every date, time, amount and name in
  each item appears in its source email. Drop or flag items that fail. Small models need this.

### 3c. A smaller model, then specialize it

Prefill time scales roughly linearly with active parameters. Rough expectations on this CPU (to be
benchmarked, not promised):

| model (Q4) | prefill est. | 5k tokens | generation est. | notes |
|---|---|---|---|---|
| Qwen3.5-4B (current) | ~25 tok/s | ~3.5 min | ~4.6 tok/s | measured |
| Gemma 4 E2B | ~50 tok/s | ~1.7 min | ~9 tok/s | ~2B effective compute; strong reported quality |
| LFM2.5-1.2B-Instruct | ~80+ tok/s | ~1 min | ~15 tok/s | hybrid conv design aimed at CPU; best-reviewed small CPU summarizer I found |
| Qwen3.5 0.8B/2B (if published) | ~50–120 tok/s | | | I couldn't confirm a 2B exists; check |

Plain 1–2B models are noticeably worse than 4B at faithfulness. That is exactly why §3a/§3b come first:
digesting one email at a time into a fixed schema is a **much easier task** than "summarize 6k tokens
into a five-section brief", and small models handle easy, narrow tasks well. A fine-tuned 1.2B model on a
narrow task like this can match or beat a general 4B model.

### 3d. Quantization and build tuning (cheap and worth an afternoon)

- **Benchmark Q4_0 against Q4_K_M** with `llama-bench -p 512 -n 128`. On x86 AVX2, llama.cpp repacks Q4_0
  (and IQ4_NL) into interleaved layouts at load time, and this is often the fastest prefill format. Public
  benchmarks don't settle it, so measure on this machine.
- Re-check `-t 4` vs `-t 3` with `-tb 4`. The 15 W chip often holds higher clocks with fewer busy cores.
- Check `-ub 512` vs 256 again for whichever model is chosen. The best setting depends on the model.
- **Power profile:** have `brief` switch to `performance` (`powerprofilesctl`) for the duration of a run
  and restore it afterwards. Given the 33 → 16 tok/s drop in the log, this may be the single
  cheapest 1.5–2x.
- Stay on llama.cpp. It gets new model architectures first and has the best x86 CPU kernels.

### 3e. The MX330 (low priority)

The NVIDIA driver currently isn't loaded (`nvidia-smi` fails). The README notes CPU beat the MX330, but if
that benchmark offloaded layers, it measured the wrong thing. With a CUDA build and `-ngl 0`, llama.cpp
can still send **large prefill batches** to the GPU and stream weights over PCIe. The MX330 has about
1.2 TFLOPS FP32 against this CPU's ~0.25. It *might* help prefill specifically. Getting there takes driver repair
and a CUDA build, which is worth one experiment later but not a foundation to build on.

---

## 4. "Tunable down to the lowest level", CLI only, live stats

### Architecture

I recommend **llama-server on 127.0.0.1 + a thin Python client**, not llama-cpp-python or raw libllama:

| option | pros | cons |
|---|---|---|
| **llama-server (current)** | newest llama.cpp, so new archs (Qwen3.5 hybrid, LFM2) work on day one; nearly every sampler knob is settable **per request**; has `/slots`, `/metrics`, `/tokenize`, `/apply-template`, prompt-progress streaming | HTTP hop (negligible) |
| llama-cpp-python | in-process, logits access | lags llama.cpp by weeks or months; hybrid/recurrent model support has trailed |
| ctypes on `libllama.so` | truly lowest level | a lot of code to maintain, and it breaks on every llama.cpp update |

"Lowest level" then means every llama.cpp **launch flag** and every **per-request field** is reachable
from one place. The raw logits and sampler chain are also reachable via `n_probs` / `post_sampling_probs`
when you want to inspect what the model was choosing between.

### One config file, every knob

```toml
# tune.toml (sketch)
[model]          path, chat_template override, alias
[server]         threads, threads_batch, ctx, batch, ubatch, flash_attn, cache_type_k/v, mlock, mmap,
                 numa, cpu_mask, prio, cache_ram, checkpoint settings, extra_args = [...]
[sampling]       temperature, top_k, top_p, min_p, typical_p, repeat_penalty/last_n, presence/frequency,
                 dry_*, xtc_*, mirostat*, seed, n_predict, samplers order, logit_bias, grammar/json_schema
[stage.map]      prompt file, schema file, sampling overrides, max_tokens
[stage.reduce]   ...
[stage.chat]     ...
[runtime]        power_profile = "performance", fail_if_on_battery = false
[profiles.fast]  / [profiles.quality]   override any of the above
```

- Prompts and schemas live in `prompts/*.txt` and `schemas/*.json`, not inside `briefer.py`.
- Any value can be overridden per run: `brief ask --set sampling.top_k=40 --set server.ubatch=512 "..."`.
- `brief config show` prints the fully resolved config and the exact `llama-server` command line.
- Launch-time flags change → the server restarts automatically. Per-request fields → no restart.

### CLI only

Drop `brief server` (the :8080 web proxy) and start llama-server with `--no-webui`. Proposed commands:

```
brief refresh [--profile fast] [--set k=v ...]   nightly job; digests new mail, reduces, writes note
brief ask "question"                             one-shot question
brief chat                                       interactive REPL (/reset /refresh /set k=v /stats /config)
brief digest [--rebuild]                         run the MAP stage only; show cache hit/miss
brief bench                                      llama-bench sweep (threads × ubatch × quant) → table
brief eval                                       run the quality eval set (§5) against current config
brief config show|edit
```

### Live stats

Shown in the terminal (one `rich` live panel, or a plain status line with `--plain`):

```
 stage: map 14/22 emails   model: lfm2.5-1.2b Q4_0   profile: fast   power: performance
 prefill  ███████████░░░░  3,412 / 4,950 tok   81.3 tok/s   ETA 19 s   cache reused 1,204 tok
 generate  176 tok   14.9 tok/s   (last 3s: 15.2)
 cpu 3.4 GHz  87 °C  ⚠ throttling     ram 1.9 GB (rss)     ctx 5,126 / 16,384
```

Sources: llama-server streaming with prompt-progress events, plus `/slots` and `/metrics` for cache and
context. CPU frequency and temperature come from `/sys`. Every run also appends one line to
`logs/runs.jsonl` (config hash, tokens, speeds, durations), so tuning changes can be compared over time.

---

## 5. Building the "specialized model" properly

1. **An eval set first (local only, never leaves the laptop).** Pick ~40 real emails and 3–4 real weeks.
   For each, write down what the brief *must* contain (dates, actions, amounts). About an hour of your time.
   Automatic metrics:
   - recall of must-have facts
   - hallucinations (facts in the output that aren't in the source)
   - schema validity
   - speed

   Without this, model and prompt choices are just a matter of taste.
2. **Compare candidates as-is** (§3c table) on the new map/reduce pipeline with the same prompts. You may
   find a 1.2–2B model is already good enough on the narrow digest task, and then you're done.
3. **If not, fine-tune (LoRA) the best small model for the MAP task.**
   - *Labels:* digests from the current 4B (or Qwen3.5-9B run overnight; per-email inputs are short,
     so ~500 emails ≈ one night), corrected by you where wrong. Your corrections are the "specialized" part.
   - *Privacy:* real mail stays local. You can **train on this CPU**: a 1.2B LoRA over ~500
     examples (~750k tokens) is about 6–8 h/epoch, so overnight is feasible. Alternatively, generate a
     **synthetic** email set (no private data) to pre-train on a free cloud GPU, then do the final pass
     on real data locally.
   - *Output:* merge LoRA → GGUF → quantize → drop into `models/`, and `brief eval` tells you if it's
     actually better.
4. The reduce step can stay on a general model or become mostly rule-based. Once items are structured,
   "write the brief" is largely sorting and grouping, which Python does perfectly.

---

## 6. Proposed order of work

| phase | what | rough effort | expected effect |
|---|---|---|---|
| 0 | fix paths after the move (§0) | 5 min | `brief` and nightly run work again |
| 1 | `tune.toml` + CLI-only + live stats + `runs.jsonl`; remove web proxy | 1 session | full control and visibility |
| 2 | `brief bench`: Q4_0 vs Q4_K_M, threads/ubatch, power profile | 1 session | likely 1.3–2x, no quality change |
| 3 | map → reduce with digest cache, JSON schema, Python rendering, hallucination guard | 1–2 sessions | nightly ~8 min → <1 min; no truncation |
| 4 | eval set (needs you, ~1 h) + `brief eval`; compare 1–2B candidates | 1 session | data-driven model choice |
| 5 | LoRA fine-tune for the digest task, only if phase 4 shows a gap | 1–2 sessions + overnight runs | specialized small model |

---

## 7. Decisions I need from you

1. **Fix the paths (§0) now?** It's tiny and tonight's run depends on it.
2. **OK to remove `brief server` (the web UI)?** You said CLI only. I'd delete it rather than keep it unused.
3. **Restructure to map → reduce (§3a)?** It changes how the brief is produced, not what it looks like.
4. **Fine-tuning data:** local-only training on real mail, or OK to use a free cloud GPU with
   **synthetic** emails for a first pass? Real mail would never leave the laptop either way.
5. **Rewrite or evolve?** `briefer.py` is a 1,400-line single file. I'd split it into a small package
   (`fetch/`, `llm/`, `pipeline/`, `cli/`) while keeping the scrapers as they are. Or I can keep the single file.

---

*Sources on small-model and CPU notes:*
[popularai.org: best CPU-only local LLMs 2026](https://www.popularai.org/p/best-cpu-only-local-llm-2026) ·
[dev.to: 5 small LLMs on a weak i5, no GPU](https://dev.to/ymir/how-i-tested-5-small-llms-on-a-weak-pc-intel-i5-no-gpu-and-found-a-winner-55cm) ·
[ertas.ai: best small LLM for local deployment](https://www.ertas.ai/best/best-small-llm-for-local-deployment) ·
[ik_llama.cpp CPU performance comparison (Q4_0/IQ4_NL prefill)](https://github.com/ikawrakow/ik_llama.cpp/discussions/164) ·
[llamafile AVX2 k-quant prompt-processing PR](https://git.tdem.in/Mozilla-Ocho/llamafile/pull/394)

---

## 8. Status (2026-12-09, after the changes)

Decisions taken (the recommendations above): web UI removed; map → reduce adopted; `briefer.py` split into a
small package (`loc_briefer/`) with the scrapers unchanged; fine-tuning data question deferred to phase 5.
Previous files are kept as `briefer.py.bak-2026-12-09` and `start-llm.sh.bak-2026-12-09`.

| phase | status | where |
|---|---|---|
| 0 paths | done earlier today | |
| 1 `tune.toml`, CLI only, live stats, `runs.jsonl` | **done** | `tune.toml`, `loc_briefer/tune.py`, `stats.py`, `llm.py`; `brief config show`, `--set`, `--profile`, `/set` in chat; `brief server` removed, `--no-webui` |
| 2 `brief bench`, power profile | **done, not run** | `loc_briefer/bench.py`; `[runtime] power_profile = "performance"` switched per run and restored |
| 3 map → reduce, digest cache, JSON schema, Python rendering, guard | **done** | `loc_briefer/pipeline.py`, `prompts/`, `schemas/` |
| 4 eval set + `brief eval` | **tooling done; needs you** | `brief eval init --n 40`, fill in `"must"`, then `brief eval [--profile fast]`; 4 synthetic `demo-*` cases included |
| 5 LoRA fine-tune | not started (only if phase 4 shows a gap) | `brief digest --export train.jsonl` produces the training set |

Not verified yet (no model was run, by request): llama-server's acceptance of every new flag
(`--no-webui`, `--prio`, `--poll`), prompt-progress streaming on `/v1/chat/completions`, the JSON schema
grammar, and real speed numbers. The pipeline itself was checked offline with a fake model on the demo emails
(rendering, date sorting, guard flagging an invented amount, digest cache hits on the second run).

Suggested first runs, in this order:

1. `brief refresh --demo --out /tmp/brief-demo` (checks the whole LLM path on fake mail, a minute or two)
2. `brief refresh` (first real run digests the whole week once; later nights only new mail)
3. `brief bench` on AC power (long), then put the winner in `tune.toml`
4. `brief eval init --n 40`, fill in the cases, `brief eval` vs `brief eval --profile fast` / `--profile small`

Changes from the sketch in §4: the chat context is unchanged (brief + email index + retrieval + saved slot
cache) apart from now working with any model's chat template; rebuilding it on digests is a later step.
