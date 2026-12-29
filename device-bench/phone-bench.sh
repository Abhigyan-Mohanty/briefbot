#!/usr/bin/env bash
# Drives the phone benchmark from the PC, smallest model first; pulls results into logs/device-bench/phone.
P=$HOME/Work/backburner/briefbot; OUT=$P/logs/device-bench/phone; mkdir -p $OUT
adb push "$(dirname "$(readlink -f "$0")")/phone-run1.sh" /data/local/tmp/llm/run1.sh >/dev/null
for m in Qwen3.5-0.8B-Q4_0 Qwen3.5-0.8B-Q4_K_M Qwen3.5-0.8B-Q8_0 Qwen3.5-0.8B-BF16 \
         LFM2.5-1.2B-Instruct-Q4_0 LFM2.5-1.2B-Instruct-Q4_K_M LFM2.5-1.2B-Instruct-Q8_0 LFM2.5-1.2B-Instruct-F16 \
         Qwen3.5-2B-Q4_0 Qwen3.5-2B-Q4_K_M Qwen3.5-2B-Q8_0 Qwen3.5-4B-Q4_0 Qwen3.5-4B-Q4_K_M gemma-4-E2B-it-Q4_0; do
  [ -s $OUT/$m.meta ] && continue
  want=$(stat -c %s $P/models/$m.gguf)   # wait until the push of this file is complete
  until [ "$(adb shell stat -c %s /data/local/tmp/llm/models/$m.gguf 2>/dev/null | tr -d '\r')" = "$want" ]; do sleep 10; done
  sleep 20   # let the phone cool a little between runs
  echo "$(date +%T) $m"
  adb shell sh /data/local/tmp/llm/run1.sh $m
  for x in json err meta; do adb pull /data/local/tmp/llm/bench/$m.$x $OUT/ >/dev/null 2>&1; done
  grep -E 'exit|seconds|peak' $OUT/$m.meta | tr '\n' ' '; echo
done
echo "phone bench done $(date +%T)"
