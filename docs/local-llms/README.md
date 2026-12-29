# Local LLMs: a guide written for briefbot

*Written 2026-12-14. Numbers marked **measured** come from this laptop's own logs
(`PHONE-BENCHMARKS.md`, `logs/runs.jsonl`, `logs/device-bench/`). Everything else is general knowledge,
and model-family details reflect the state of things in late 2026. Check the model cards before relying on them.*

| # | Document | Answers |
|---|---|---|
| 1 | [How local LLMs work](01-how-local-llms-work.md) | What's inside a model file, what happens between your prompt and the answer, and why reading and writing run at different speeds. |
| 2 | [What they need to run properly](02-what-they-need.md) | RAM, memory bandwidth, CPU/GPU compute, storage, thermals and software, each with a formula you can apply and checked against this laptop. |
| 3 | [What kinds exist](03-kinds-of-local-llms.md) | Sizes, architectures (dense, MoE, hybrid), training stages (base, instruct, reasoning), specialities, file formats and quantizations, licences, runtimes. |
| 4 | [How to choose one for you](04-choosing-a-model.md) | A seven-step method (define the job, budget the hardware, shortlist, quantize, benchmark, evaluate, tune) and the pitfalls. |
| 5 | [My pick for briefbot, and why](05-pick-for-briefbot.md) | The recommendation for this job on this laptop, with the measurements behind it and what would change it. |

## The short version

- An LLM is a big file of numbers (weights). Running it means multiplying your text through those numbers
  once per output token. **Reading** your prompt is limited by **compute**. **Writing** the answer is limited by
  **memory bandwidth**: the whole model is streamed from RAM for each token.
- On this laptop (i7-10510U, 15 GB RAM, no usable GPU) that gives a measured limit of about **15–17 GB/s of
  weights per second** when writing. A 2.7 GB model therefore writes about 6 tokens/s, and a 0.5 GB model about 28.
- To choose a model: decide what the job needs, work out what fits, shortlist 3–4 models, then **measure speed
  with `brief bench` and quality with `brief eval` on your own mail**. Leaderboards don't settle it.
- **For briefbot:** keep **Qwen3.5-4B Q4_K_M** for the unattended nightly digest, where getting the facts right
  matters more than speed, and use **Gemma 4 E2B Q4_K_M** for interactive chat, where it reads prompts about 5× faster and writes about 2× faster. Doc 5 explains
  this and lists what still has to be measured (mainly: fill in the eval set).
