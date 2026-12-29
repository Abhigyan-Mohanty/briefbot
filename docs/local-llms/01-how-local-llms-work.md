# 1. How local LLMs work

A "local LLM" is a large language model whose weights sit on your own disk and whose arithmetic runs on
your own CPU, GPU or phone. Nothing is sent to a server. A cloud model works the same way inside; the
difference is only where the computation runs and who controls it.

---

## 1.1 What is actually in the model file

Take `models/Qwen3.5-4B-Q4_K_M.gguf` (2.74 GB). It contains:

| part | what it is | share of the file |
|---|---|---|
| **Weights** | about 4 billion numbers arranged as matrices: one set per layer (attention or linear-attention, feed-forward), plus the embedding table that turns tokens into vectors and back | ~99% |
| **Tokenizer** | the vocabulary (~150k–250k pieces of text) and the rules for splitting text into them | small |
| **Chat template** | a small Jinja script that wraps messages in the special markers the model was trained on (`<\|im_start\|>user …`) | tiny |
| **Metadata** | architecture name, layer count, context length, RoPE settings, quantization type | tiny |

The model has no database, no internet access and no memory between calls. Everything it "knows" is
encoded in those weights, frozen at its training cutoff. Everything it knows about *your* mail has to be
put into the prompt each time. That is why briefbot fetches mail and builds a context.

## 1.2 Tokens

Models don't read characters or words. They read **tokens**: frequent chunks of text. Rough rules for English:

- 1 token ≈ ¾ of a word ≈ 4 characters
- a typical email of 200 words ≈ 270 tokens
- dates, numbers, Indian rupee amounts, names and non-English text cost more tokens per character

Every speed in these docs is in **tokens per second (tok/s)**, and every context limit is a token count.

## 1.3 The core loop: predict one token, append, repeat

An LLM does one thing: given a sequence of tokens, it outputs a **probability for every possible next
token**. Generating text is a loop:

```
prompt tokens ─► [model] ─► probabilities ─► pick one token ─► append it ─► [model] ─► … until <end>
```

Inside `[model]`, each token's vector passes through N layers (Qwen3.5-4B has a few dozen). Each layer:

1. **Mixes information between tokens.** In a classic transformer this is *attention*: each token looks back
   at all earlier tokens and decides which ones matter. Newer **hybrid** models (Qwen3.5, LFM2.5) replace
   most attention layers with cheaper *linear-attention* or *convolution* layers and keep a few full-attention
   layers. See doc 3.
2. **Transforms each token on its own** with a feed-forward network (two or three big matrix multiplies).
   Most of the weights are here.

After the last layer, the vector is projected onto the vocabulary to get the next-token probabilities.

### Why this matters in practice

- The model can only "see" what's in its **context window** (prompt + what it has written so far).
- It never looks anything up. If a fact isn't in the context and wasn't learnt in training, it will still
  produce a plausible-sounding token. That is **hallucination**, and it's why briefbot has the guard
  that checks every date, amount and name against the source email.

## 1.4 The two phases: prefill (reading) and decode (writing)

This is the most important idea for running models locally, because the two phases are limited by different parts of the hardware.

| | **Prefill** (prompt processing, "pp") | **Decode** (token generation, "tg") |
|---|---|---|
| what happens | all prompt tokens go through the model **together**, in batches | **one** new token goes through the model at a time |
| work per step | big matrix × matrix multiplies, so the weights are reused across many tokens | matrix × vector, so every weight is read from RAM **for one token** |
| limited by | **compute** (FLOPs: cores, SIMD width, clock) | **memory bandwidth** (GB/s from RAM to CPU) |
| rule of thumb | ≈ 2 × parameters FLOPs per token | ≈ model bytes read per token |
| Qwen3.5-4B Q4_K_M here (measured) | **~30–39 tok/s** | **~5.3–6.0 tok/s** |
| LFM2.5-1.2B Q4_0 here (measured) | ~100–120 tok/s | ~22 tok/s |

Consequences:

- **Reading is 5–20× faster than writing.** A brief that makes the model *write* a lot is slow; one that
  makes it *read* a lot is less so. This is why briefbot has the model emit compact JSON items and lets
  Python write the Markdown.
- **Cutting the model size in half roughly doubles both speeds.** Bytes and FLOPs both scale with size.
- A GPU helps prefill most (thousands of cores), and helps decode only if the **whole model fits in VRAM**
  (fast VRAM bandwidth).

## 1.5 The KV cache and the context window

During attention, each token produces a *key* and a *value* vector per attention layer. Instead of
recomputing them for every new token, the runtime keeps them in the **KV cache**.

- The KV cache **grows linearly with context length** and is the main reason long contexts need more RAM
  (formula in doc 2).
- It makes decode cheap per step: only the new token is computed.
- It can be **saved and restored**. briefbot's `.cache/slots/` does this. The chat context (brief +
  email index) is read once in a few minutes, saved, and restored in about a second the next time.
- It enables **prefix caching**. If two requests start with the same tokens (briefbot's map prompts all
  share one system prompt), the shared part is computed once. The `cached_tokens` field in
  `logs/runs.jsonl` counts these: the last refresh reused 704 tokens and only had to read 575 new ones.
- The **context window** (e.g. 32k tokens, `-c 32768` in briefbot's launch line) is the maximum number of tokens the
  cache can hold. Past it, the runtime must drop or refuse tokens. Models also get **worse well before** their
  advertised limit, especially small ones: facts in the middle of a long prompt get missed.

## 1.6 Picking the next token: sampling

The model outputs probabilities; a **sampler** picks the actual token.

| setting | effect | briefbot |
|---|---|---|
| greedy (temperature 0) | always the most likely token: deterministic and repeatable | used for digests |
| temperature | > 0 flattens the distribution for more variety (and more errors) | chat can use it |
| top-k / top-p / min-p | only consider the most likely candidates | |
| repetition / DRY penalties | discourage loops | |
| **grammar / JSON schema** | **forbids** any token that would break a given format | `schemas/*.json`, `*.gbnf` |

Constrained decoding (the last row) is very useful for small models. The model *cannot* produce invalid
JSON, so the output always parses. It still can produce *wrong* JSON, which is what the guard is for.

## 1.7 Instruct tuning, chat templates and "thinking"

- A **base** model only continues text. An **instruct** (chat) model was further trained to follow
  instructions in a conversation format. You almost always want the instruct version (`-Instruct`, `-it`).
- The **chat template** turns `[{"role":"system",…},{"role":"user",…}]` into the exact token markup the model
  was trained on. A wrong template quietly makes any model much worse. llama-server reads it from the GGUF.
- **Reasoning ("thinking") models** write a hidden chain of thought before answering. It improves hard
  reasoning but can multiply the number of *generated* tokens by 5–50×, which is the slow phase on a CPU. briefbot
  runs Qwen3.5 with `--reasoning off` for this reason: extracting a date from an email doesn't need it.

## 1.8 Quantization: why a 4-billion-parameter model is 2.7 GB and not 8

Training stores each weight as a 16-bit number (BF16/FP16): 4B params × 2 bytes = 8 GB. **Quantization**
stores weights with fewer bits, in small blocks that share a scale factor:

| format | bits/weight (≈) | Qwen3.5-4B size | quality vs 16-bit |
|---|---|---|---|
| BF16 | 16 | 8.4 GB | reference |
| Q8_0 | 8.5 | 4.5 GB | practically identical |
| Q6_K | 6.6 | ~3.4 GB | very close |
| Q5_K_M | 5.7 | ~3.0 GB | close |
| **Q4_K_M** | ~4.8 | **2.74 GB** | small, usually acceptable loss; the common default |
| Q4_0 | 4.5 | 2.58 GB | slightly worse than Q4_K_M |
| Q3_K_M / IQ3 | ~3.5–3.9 | ~2.1 GB | noticeable loss, worse for small models |
| Q2_K / IQ2 | ~2.6–3 | ~1.6 GB | large loss; only for very big models |

Fewer bits means a smaller file, less RAM, and faster decode (fewer bytes to stream). The cost is some
accuracy. **Small models suffer more from heavy quantization than big ones**, because they have less
redundancy. Doc 2 and doc 4 explain how to pick one.

## 1.9 The software stack on this laptop

```
briefbot (Python)                       loc_briefer/llm.py: builds prompts, sends HTTP, streams tokens
      │  HTTP, OpenAI-compatible API  (127.0.0.1:8081/v1/chat/completions)
      ▼
llama-server  (bin/llama.cpp/current)   loads the GGUF, keeps the KV cache, samples, applies grammar
      │
      ▼
ggml kernels (AVX2/FMA on this CPU)     the actual matrix maths, multi-threaded (-t 4)
      │
      ▼
models/*.gguf  (memory-mapped from NVMe into RAM)
```

Other stacks do the same job with different trade-offs (doc 3, §3.7): **Ollama** and **LM Studio** wrap
llama.cpp with model downloads and a UI. **vLLM/SGLang** serve many users on big GPUs. **MLX** targets Apple Silicon.

## 1.10 One briefbot refresh, explained with the concepts above

From the 2026-12-14 00:03 run in `logs/runs.jsonl` (Qwen3.5-4B Q4_K_M, total 79.9 s):

| step | concept | numbers |
|---|---|---|
| start llama-server, mmap 2.74 GB, build compute buffers | loading | ~25 s (the part not covered by the stages below) |
| **map**: 2 new emails → JSON items | prefill + constrained decode, **prefix cache** reused the shared system prompt | 575 new + 704 cached prompt tokens in 17.0 s (~34 tok/s); 39 tokens written in 6.4 s (~6 tok/s) |
| guard | plain Python, no LLM | 2 items flagged ⚠ |
| **reduce/dedupe**: one call over all items | prefill-heavy, almost no writing | 1,022 tokens read in 30.4 s; 5 tokens written |
| render Markdown, sort by date | plain Python | instant |
| stop server | frees ~4.8 GB RAM | |

Most of the time goes to *reading*, and the model writes very little, which is the cheap direction. This is
how the earlier one-shot design (8 min 15 s, see `THOUGHTS-fast-specialized-briefer.md`) became 80 s
without changing the model.
