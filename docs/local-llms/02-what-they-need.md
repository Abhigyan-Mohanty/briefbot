# 2. What local LLMs need to run properly

A local model needs five things: **memory to hold it**, **bandwidth to stream it**, **compute to process
prompts**, **cooling and power to sustain that**, and **software that supports its architecture on your
hardware**. Each section gives a formula and checks it against this laptop.

**This laptop** (used throughout):

| | |
|---|---|
| CPU | Intel i7-10510U: 4 cores / 8 threads, 15 W, AVX2 + FMA + F16C, **no AVX-512, no VNNI** |
| RAM | 15 GB total, ~7 GB typically free with a desktop session open; 4 GB swap |
| GPU | Intel UHD (iGPU) + NVIDIA GeForce **MX330, 2 GB VRAM** |
| Disk | NVMe, 267 GB free |
| Runtime | llama.cpp b13045, CPU backend (`-dev none`), 4 threads |

---

## 2.1 Memory (RAM or VRAM): can it load at all?

```
RAM needed ≈ model file size
           + KV cache            (grows with context length)
           + compute buffers     (scales with batch/ubatch size; a few hundred MB)
           + runtime overhead    (~100–300 MB)
           + headroom for everything else you have open
```

### KV cache size

For a standard transformer:

```
KV bytes per token = 2 (K and V) × attention layers × KV heads × head dim × bytes per element
KV total           = that × context length
```

Illustrative, for a typical ~4B dense model (36 layers, 8 KV heads, head dim 128, FP16):
2 × 36 × 8 × 128 × 2 B = **144 KB per token**, so **4.5 GB at 32k context**, more than the weights.
Ways to shrink it:

- **Quantize the KV cache.** `-ctk q8_0 -ctv q8_0` (briefbot already does this) halves it with almost no quality loss.
- **Use a hybrid architecture.** Qwen3.5 and LFM2.5 have full attention in only a fraction of their layers,
  and the other layers keep a small fixed-size state. Their KV cache is several times smaller than a classic
  transformer's at the same context.
- **Use a shorter context** (`-c`). Only reserve what the job uses.

### Measured on this laptop

| model | file | peak RAM, short prompt (bench) | as briefbot runs it (32k ctx, q8 KV) |
|---|--:|--:|--:|
| Qwen3.5-0.8B Q4_K_M | 0.53 GB | 0.77 GB | |
| LFM2.5-1.2B Q4_K_M | 0.73 GB | 1.20 GB | |
| Qwen3.5-2B Q4_K_M | 1.28 GB | 1.80 GB | |
| Gemma 4 E2B Q4_K_M | 3.11 GB | 3.46 GB | |
| Qwen3.5-4B Q4_K_M | 2.74 GB | 3.68 GB | ~4.8 GB |
| Qwen3.5-9B Q4_K_M | 5.68 GB | — | ~7 GB (est.) |

**Rule for this laptop:** with ~7 GB free in a normal session, anything up to a ~5 GB file is comfortable.
The 9B (5.7 GB) fits but leaves little room, so you'd need to close the browser. If a model doesn't fit, the OS
swaps to disk and speed drops by 10–100×.

### Hard limits that aren't about total RAM

- **32-bit systems** can address at most ~3 GB per process. That is why the moto g(6) can't load anything over ~2 GB
  even though it has 3.7 GB RAM (`PHONE-BENCHMARKS.md`).
- **VRAM is separate from RAM.** The MX330's 2 GB can hold only the smallest models whole.

## 2.2 Memory bandwidth: how fast can it write?

During decode, roughly the whole model is read from memory **for every generated token** (§1.4):

```
generation speed (tok/s) ≈ effective memory bandwidth (GB/s) ÷ bytes read per token (≈ file size in GB)
```

### Checked against this laptop (measured tg from `PHONE-BENCHMARKS.md`)

| model | file (GB) | measured tg (tok/s) | tg × size = GB/s actually streamed |
|---|--:|--:|--:|
| Qwen3.5-0.8B Q4_K_M | 0.53 | 27.9 | 14.8 |
| LFM2.5-1.2B Q4_K_M | 0.73 | 24.0 | 17.5 |
| Qwen3.5-2B Q4_K_M | 1.28 | 13.2 | 16.9 |
| Qwen3.5-4B Q4_K_M | 2.74 | 6.0 | 16.5 |
| Qwen3.5-9B Q4_K_M (chat runs) | 5.68 | 3.3 | 18.7 |
| Gemma 4 E2B Q4_K_M | 3.11 | 11.4 | *35.5, the exception, see below* |

Almost every model lands at **15–19 GB/s**. That number is this laptop's practical decode bandwidth (the
DDR4's theoretical peak is roughly double; CPUs rarely reach more than 50–60% of it). With it you can predict the decode
speed of *any* dense model before downloading it: a 4 GB file will write about 4 tok/s here.

**The exception teaches something.** Gemma 4 E2B "streams" 35 GB/s, which is impossible. The explanation is that a large part
of its file is **per-layer embedding tables** that are *looked up* (a few rows per token), not multiplied
in full. So its **per-token cost is that of a ~2B model even though the file is 3.1 GB**. Mixture-of-experts models
behave the same way (doc 3): only the *active* parameters count for speed, but *all* of them count for RAM.

**Faster hardware for decode** means more bandwidth: dual-channel DDR5 (~60–90 GB/s), Apple M-series unified memory
(100–800 GB/s), or a GPU's VRAM (200–1000+ GB/s) **if the model fits in it**.

## 2.3 Compute: how fast can it read?

```
prefill FLOPs per token ≈ 2 × active parameters
prefill speed (tok/s)   ≈ sustained FLOPS ÷ (2 × active params)
```

Qwen3.5-4B: ~8 GFLOP/token × ~35 tok/s ≈ **~280 GFLOPS**, close to what 4 Skylake-class cores with AVX2 FMA
can sustain in 15 W. Thread and batch flags can't make that much faster (`THOUGHTS-fast-specialized-briefer.md` §1).

What raises compute:

| feature | where | effect on prefill |
|---|---|---|
| AVX2 + FMA | this laptop | baseline for x86 |
| AVX-512, AVX-VNNI / AMX | newer Intel/AMD | ~1.5–3× per core on quantized weights |
| ARM NEON dotprod / i8mm | modern phones, Apple, Snapdragon X | large gains on quantized maths |
| plain 32-bit NEON | moto g(6) | 10–15× slower than this PC (measured) |
| any real GPU | | 10–100× faster prefill |

**Quantization format affects compute too.** On this CPU, Q4_K_M read prompts *faster* than Q4_0 for every model
measured (e.g. Qwen3.5-4B 35.1 vs 29.2 tok/s, Gemma E2B 187 vs 156), even though some public benchmarks favour
Q4_0 on AVX2. Unquantized BF16 is slow here because this CPU has no native BF16 arithmetic. Always measure on your own machine.

## 2.4 GPU: when it helps and when it doesn't

| situation | result |
|---|---|
| whole model + KV cache fit in VRAM | big win: fast prefill **and** fast decode |
| model partly offloaded (`-ngl N`) | decode is still limited by the slow part (CPU RAM), so the gain is moderate; PCIe transfers add overhead |
| model on CPU, GPU only for big prefill batches | can help prefill on a strong GPU; on a weak one it often loses to the CPU |
| GPU with little VRAM (≤ 2–4 GB) | only small models fit |

**The MX330** (2 GB, entry-level Pascal, ~48–56 GB/s VRAM): small models (Qwen3.5-0.8B/2B, LFM2.5-1.2B at Q4)
would fit entirely, and its bandwidth is ~3× the CPU's 16 GB/s, so decode *might* be faster for those. The
README records that the CPU won the earlier test, so treat this as one experiment to try with a CUDA build, not something to plan around.
Models of 4B and up don't fit.

## 2.5 Storage and loading

- Model files are large (0.5–6 GB here; 20–400 GB for big models). `models/` holds about 30 GB right now; unused
  quants can be deleted.
- llama.cpp **memory-maps** the file. Loading from NVMe takes seconds, and repeated loads come from the page
  cache. In briefbot's nightly run, start-up is ~25 s of the 80 s, so a model that's already loaded saves that time.
- Loading from an HDD or a network drive can take minutes.

## 2.6 Thermals and power: sustaining the speed

A 15 W laptop chip can't hold its peak clock. Measured effects in this project:

- prefill dropped **33 → 22 → 16 tok/s** across one long run (throttling at 80–87 °C)
- `balance_power` on battery was **~5× slower**, so briefbot switches to the `performance` profile per run
  (`[runtime]` in `tune.toml`) and restores the previous one afterwards
- the last nightly runs reached **79–83 °C**

Needs: AC power for long jobs, clear vents, and possibly `-t 3` instead of `-t 4` (fewer busy cores can hold
higher clocks; `brief bench` measures it). On the phone: keep it on the charger and idle.

## 2.7 Software

| need | why | here |
|---|---|---|
| a runtime that supports the **architecture** | new designs (hybrid, PLE, MoE variants) need new kernels | llama.cpp b13045 supports Qwen3.5, LFM2.5 and Gemma 4 |
| a build for your **CPU features / GPU** | AVX2 build vs AVX-512 build vs CUDA/Vulkan/Metal | official x64 build; custom armv7 build for the phone |
| the right **file format** | GGUF for llama.cpp/Ollama/LM Studio; safetensors for vLLM/transformers; MLX for Apple | GGUF |
| correct **chat template** | wrong template = silently worse answers | read from the GGUF |
| an **API** your code can use | OpenAI-compatible HTTP is the common standard | llama-server on 127.0.0.1:8081 |
| GPU **drivers** (if using one) | CUDA needs a matching NVIDIA driver | `nvidia-smi` works now; no CUDA build installed |

## 2.8 Quick reference: what runs well on what (Q4_K_M, dense models)

| hardware | comfortable model size | typical decode | notes |
|---|---|---|---|
| old/32-bit phone (moto g(6)) | ≤ 1 B | 4–6 tok/s | ~2 GB hard cap |
| modern phone, 8–12 GB | 1–4 B | 5–20 tok/s | NPU support varies |
| **this laptop (16 GB, 15 W, no GPU)** | **1–4 B; 9 B possible** | **6 tok/s at 4 B, 3 tok/s at 9 B** | prefill is the bottleneck for long prompts |
| desktop, 32 GB DDR5, 8+ cores | 7–14 B; 30B-A3B MoE | 8–20 tok/s | |
| gaming GPU, 12–16 GB VRAM | 7–14 B in VRAM; ~24 B at low quant | 40–100+ tok/s | |
| 24 GB GPU (RTX 3090/4090) | up to ~32 B | 30–60 tok/s | |
| Apple M-series, 32–128 GB | 14–70 B; large MoE | 10–60 tok/s | unified memory is the advantage |
| multi-GPU / server | 70 B – 400 B+ | varies | not "local" for most people |
