#!/usr/bin/env bash
# PC baseline: llama-bench pp128/tg32, 4 threads, 3 reps, per model; peak RSS via /usr/bin/time.
P=$HOME/Work/backburner/briefbot; OUT=$P/logs/device-bench/pc; B=$P/bin/llama.cpp/current
for m in Qwen3.5-0.8B-Q4_0 Qwen3.5-0.8B-Q4_K_M Qwen3.5-0.8B-Q8_0 Qwen3.5-0.8B-BF16 \
         LFM2.5-1.2B-Instruct-Q4_0 LFM2.5-1.2B-Instruct-Q4_K_M LFM2.5-1.2B-Instruct-Q8_0 LFM2.5-1.2B-Instruct-F16 \
         Qwen3.5-2B-Q4_0 Qwen3.5-2B-Q4_K_M Qwen3.5-4B-Q4_0 Qwen3.5-4B-Q4_K_M gemma-4-E2B-it-Q4_0 gemma-4-E2B-it-Q4_K_M Qwen3.5-2B-Q8_0; do
  f=$P/models/$m.gguf
  while [ ! -s "$f" ]; do sleep 10; done   # 2B-Q8_0 may still be downloading
  [ -s $OUT/$m.json ] && continue
  echo "$(date +%T) $m"
  LD_LIBRARY_PATH=$B /usr/bin/time -v -o $OUT/$m.time $B/llama-bench -m "$f" -t 4 -p 128 -n 32 -r 3 -o json > $OUT/$m.json 2> $OUT/$m.err \
    || echo "  FAILED (see $OUT/$m.err)"
  grep -E 'Maximum resident' $OUT/$m.time
done
echo "PC bench done $(date +%T)"
