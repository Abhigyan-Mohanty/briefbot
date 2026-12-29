# Phone vs PC: local LLM benchmarks

Measured 2026-12-11 19:51 with llama.cpp b13045 (`llama-bench`, prompt 128 tokens, generation 32 tokens). Raw results: `logs/device-bench/{pc,phone}/` (llama-bench JSON, stderr, peak memory, temperatures).

## Devices

| | Phone | PC |
|---|---|---|
| Device | Motorola moto g(6) (`ali`) | this laptop |
| CPU | Snapdragon 450: 8× Cortex-A53 @ 1.8 GHz | Intel i7-10510U: 4 cores / 8 threads, AVX2 |
| OS / ABI | Android 9, **32-bit only** (armv7l kernel, armeabi-v7a userspace) | Linux x86-64 |
| RAM | 3.7 GB (≈2.4 GB free) | 15 GB |
| llama.cpp build | own build for armeabi-v7a + NEON (`-march=armv8-a`), 8 threads | official x64 release, 4 threads |
| Link to PC | USB 2.0 (adb, ~32 MB/s for copying models) | – |

## Results

Speeds in tokens/second (higher is better). **pp** = reading the prompt, **tg** = writing the answer. RAM = peak resident memory of the benchmark process. ×slower = PC speed ÷ phone speed.

| Model | Quant | File | Phone pp | Phone tg | Phone RAM | PC pp | PC tg | PC RAM | pp ×slower | tg ×slower |
|---|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| Qwen3.5-0.8B | Q4_0 | 0.51 GB | 17.8 | 5.77 | 0.54 GB | 203.4 | 28.54 | 0.83 GB | 11× | 5× |
| Qwen3.5-0.8B | Q4_K_M | 0.53 GB | 15.1 | 5.33 | 0.56 GB | 230.6 | 27.94 | 0.77 GB | 15× | 5× |
| Qwen3.5-0.8B | Q8_0 | 0.81 GB | 16.1 | 4.78 | 0.82 GB | 160.6 | 19.78 | 0.87 GB | 10× | 4× |
| Qwen3.5-0.8B | BF16 (unquantized) | 1.52 GB | 1.8 | 1.01 | 1.48 GB | 127.9 | 10.95 | 1.46 GB | 70× | 11× |
| LFM2.5-1.2B-Instruct | Q4_0 | 0.70 GB | 10.2 | 4.01 | 0.68 GB | 109.1 | 24.88 | 1.23 GB | 11× | 6× |
| LFM2.5-1.2B-Instruct | Q4_K_M | 0.73 GB | 9.2 | 5.42 | 0.71 GB | 133.6 | 23.97 | 1.20 GB | 14× | 4× |
| LFM2.5-1.2B-Instruct | Q8_0 | 1.25 GB | 9.7 | 3.93 | 1.19 GB | 94.1 | 14.60 | 1.21 GB | 10× | 4× |
| LFM2.5-1.2B-Instruct | F16 (unquantized) | 2.34 GB | **out of memory** | – | – | 65.1 | 7.88 | 2.23 GB | – | – |
| Qwen3.5-2B | Q4_0 | 1.21 GB | 7.7 | 3.07 | 1.20 GB | 76.2 | 13.88 | 1.91 GB | 10× | 5× |
| Qwen3.5-2B | Q4_K_M | 1.28 GB | 6.3 | 2.65 | 1.26 GB | 91.2 | 13.24 | 1.80 GB | 14× | 5× |
| Qwen3.5-2B | Q8_0 | 2.01 GB | 6.6 | 2.21 | 1.95 GB | 63.1 | 8.67 | 1.99 GB | 10× | 4× |
| Qwen3.5-2B | BF16 (unquantized) | 3.78 GB | **can't load** | – | – | not run | – | – | – | – |
| gemma-4-E2B-it | Q4_0 | 3.04 GB | **out of memory** | – | – | 155.5 | 11.87 | 3.55 GB | – | – |
| gemma-4-E2B-it | Q4_K_M | 3.11 GB | **can't load** | – | – | 186.7 | 11.37 | 3.46 GB | – | – |
| gemma-4-E2B-it | Q8_0 | 5.05 GB | **can't load** | – | – | not run | – | – | – | – |
| gemma-4-E2B-it | BF16 (unquantized) | 9.31 GB | **can't load** | – | – | not run | – | – | – | – |
| Qwen3.5-4B | Q4_0 | 2.58 GB | **out of memory** | – | – | 29.2 | 6.37 | 4.11 GB | – | – |
| Qwen3.5-4B | Q4_K_M | 2.74 GB | **out of memory** | – | – | 35.1 | 6.02 | 3.68 GB | – | – |
| Qwen3.5-4B | Q8_0 | 4.48 GB | **can't load** | – | – | not run | – | – | – | – |
| Qwen3.5-4B | BF16 (unquantized) | 8.42 GB | **can't load** | – | – | not run | – | – | – | – |

### Models the phone could not run

The phone runs a 32-bit Android, so one process can address at most ~3 GB, shared with the program, its libraries and the compute buffers. In practice **the largest model that loads is ~2.0 GB** (Qwen3.5-2B-Q8_0, 2.01 GB, worked); everything from 2.34 GB up failed:

- **LFM2.5-1.2B-Instruct-F16** (2.34 GB): `mmap failed: Out of memory`.
- **Qwen3.5-4B-Q4_0** (2.58 GB): `mmap failed: Out of memory`.
- **Qwen3.5-4B-Q4_K_M** (2.74 GB): `mmap failed: Out of memory`.
- **gemma-4-E2B-it-Q4_0** (3.04 GB): `mmap failed: Out of memory`.
- Loading without mmap (`--load-mode none`) was tried for LFM2.5-1.2B-F16 and Qwen3.5-4B-Q4_0 and failed with `unable to allocate CPU buffer`: the limit is the address space, not the loading method.
- **Qwen3.5-2B-BF16** (3.78 GB): not attempted, larger than the phone's 32-bit address space (~3 GB usable per process) and its free RAM (~2.4 GB).
- **Qwen3.5-4B-Q8_0** (4.48 GB): not attempted, larger than the 32-bit address space and free RAM.
- **Qwen3.5-4B-BF16** (8.42 GB): not attempted, larger than the 32-bit address space and free RAM (also more than half the PC's 15 GB).
- **gemma-4-E2B-it-Q4_K_M** (3.11 GB): not attempted, larger than gemma-4-E2B-it-Q4_0, which already fails to load.
- **gemma-4-E2B-it-Q8_0** (5.05 GB): not attempted, larger than the 32-bit address space.
- **gemma-4-E2B-it-BF16** (9.31 GB): not attempted, larger than the 32-bit address space.

### Notes on the numbers

- **Phone results vary run to run** (other apps, thermals, CPU governor). Qwen3.5-0.8B-Q4_0 measured pp 15.9 / tg 3.9 in the main sweep and pp 17.8 / tg 5.8 in a re-run 20 minutes later (the table shows the re-run). Read differences under ~30% between phone rows as noise.
- **Unquantized (BF16/F16) is the worst choice on the phone**: its 32-bit ARM cores have no BF16 arithmetic, so Qwen3.5-0.8B-BF16 ran at 1.8 / 1.0 tok/s, 9× slower than its Q8_0 at prompt reading. On the PC, BF16 is only ~1.3–2.6× slower than Q4/Q8.
- **Q8_0 costs nothing in prompt speed on the phone** (Qwen3.5-0.8B: 16.1 vs 15–18 tok/s for Q4) while being near-lossless, so it is the best quantization there. On the PC, Q4_K_M is fastest for prompts.
- The first phone sweep used a build without large-file support, so every GGUF over 2 GiB failed with `failed to read magic`; those models were re-run with the fixed build (`-D_FILE_OFFSET_BITS=64`) and then failed for the memory reason above. First-build logs: `logs/device-bench/phone/first-build/`.

## What this means for the briefer

Estimated time for real workloads from `logs/runs.jsonl` (new prompt tokens ÷ pp + generated tokens ÷ tg). The estimate matches the PC's recorded runs: the first full digest with Qwen3.5-4B Q4_K_M predicts 459 s, the log says 467 s. Long prompts read somewhat slower than the 128-token test, so treat phone figures as a lower bound.

| Model | Device | Daily refresh (2 new emails + dedupe) | One chat answer | First full digest (81 emails) |
|---|---|--:|--:|--:|
| Qwen3.5-4B-Q4_K_M | PC | 31 s | 67 s | 8 min |
| Qwen3.5-0.8B-Q4_0 | PC | 5 s | 14 s | 2 min |
| Qwen3.5-0.8B-Q4_0 | Phone | 59 s | 84 s | 13 min |
| Qwen3.5-0.8B-Q4_K_M | PC | 5 s | 14 s | 87 s |
| Qwen3.5-0.8B-Q4_K_M | Phone | 69 s | 2 min | 14 min |
| Qwen3.5-0.8B-Q8_0 | PC | 7 s | 19 s | 2 min |
| Qwen3.5-0.8B-Q8_0 | Phone | 65 s | 2 min | 14 min |
| Qwen3.5-0.8B-BF16 | PC | 9 s | 33 s | 3 min |
| Qwen3.5-0.8B-BF16 | Phone | 9 min | 10 min | 1.8 h |
| LFM2.5-1.2B-Instruct-Q4_0 | PC | 10 s | 17 s | 2 min |
| LFM2.5-1.2B-Instruct-Q4_0 | Phone | 2 min | 2 min | 21 min |
| LFM2.5-1.2B-Instruct-Q4_K_M | PC | 8 s | 17 s | 2 min |
| LFM2.5-1.2B-Instruct-Q4_K_M | Phone | 2 min | 2 min | 21 min |
| LFM2.5-1.2B-Instruct-Q8_0 | PC | 12 s | 27 s | 3 min |
| LFM2.5-1.2B-Instruct-Q8_0 | Phone | 2 min | 2 min | 22 min |
| Qwen3.5-2B-Q4_0 | PC | 14 s | 30 s | 4 min |
| Qwen3.5-2B-Q4_0 | Phone | 2 min | 3 min | 27 min |
| Qwen3.5-2B-Q4_K_M | PC | 12 s | 30 s | 3 min |
| Qwen3.5-2B-Q4_K_M | Phone | 3 min | 3 min | 33 min |
| Qwen3.5-2B-Q8_0 | PC | 18 s | 45 s | 5 min |
| Qwen3.5-2B-Q8_0 | Phone | 3 min | 4 min | 34 min |

## Phone temperature and run time

Hottest thermal zone before/after each benchmark (20 s pause between runs), and wall time for the whole run (load + 2 repetitions of pp128 and tg32).

| Model | Before | After | Run time |
|---|--:|--:|--:|
| LFM2.5-1.2B-Instruct-Q4_0 | 36 °C | 42 °C | 64 s |
| LFM2.5-1.2B-Instruct-Q4_K_M | 37 °C | 43 °C | 58 s |
| LFM2.5-1.2B-Instruct-Q8_0 | 37 °C | 43 °C | 63 s |
| Qwen3.5-0.8B-BF16 | 35 °C | 39 °C | 5 min |
| Qwen3.5-0.8B-Q4_0 | 34 °C | 40 °C | 39 s |
| Qwen3.5-0.8B-Q4_K_M | 35 °C | 39 °C | 44 s |
| Qwen3.5-0.8B-Q8_0 | 34 °C | 39 °C | 44 s |
| Qwen3.5-2B-Q4_0 | 36 °C | 44 °C | 80 s |
| Qwen3.5-2B-Q4_K_M | 39 °C | 43 °C | 2 min |
| Qwen3.5-2B-Q8_0 | 39 °C | 44 °C | 2 min |

## Recommendation

- **The PC is faster on every model the phone can run: 10–15× at reading prompts and 4–6× at writing (70× / 11× for unquantized BF16).** The phone can't run the briefer's default Qwen3.5-4B at all, so moving work to the phone means a smaller model and slower runs. Use it to keep the laptop's CPU, RAM and fans free (e.g. an unattended nightly refresh), not for speed.
- Best model on the phone: **Qwen3.5-0.8B-Q8_0** (the `phone` profile). A daily refresh takes about a minute and a chat answer about 2 minutes. Qwen3.5-2B-Q4_0 is the largest sensible choice: smarter but about 2× slower. Check quality with `brief eval --profile phone` before relying on it: 0.8B is much weaker than the 4B at extraction.
- Keep the phone on the charger and preferably idle; it throttles and other apps slow it down.

## Using the phone from the briefer

```
brief refresh --profile phone        # one run on the phone
brief chat --profile phone
brief config show --profile phone    # shows the adb command that starts llama-server on the phone
```

To make it the default, set `runtime.profile = "phone"` in `tune.toml`. Settings live in `[phone]` (serial, folder on the phone, ports) and `[profiles.phone]`. On first use brief copies the 32-bit llama-server and the model to `/data/local/tmp/llm` on the phone (only when missing or changed), forwards 127.0.0.1:8081 to the phone over USB, and stops the server on the phone afterwards. Saved assistant caches are mirrored to `.cache/slots/`. Phone build details: `bin/llama.cpp/android-armv7-b13045/BUILD.txt`.

