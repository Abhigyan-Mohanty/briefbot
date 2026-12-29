# Runs on the phone: one llama-bench, peak RSS (VmHWM) polled, 25-minute timeout. Usage: sh run1.sh MODEL
cd /data/local/tmp/llm && mkdir -p bench && m=$1 && o=bench/$m
temp() { cat /sys/class/thermal/thermal_zone*/temp 2>/dev/null | sort -n | tail -1; }
echo "temp_before $(temp)" > $o.meta; echo "memavail_before_kb $(grep MemAvailable /proc/meminfo | tr -s ' ' | cut -d' ' -f2)" >> $o.meta
start=$(date +%s)
./llama-bench -m models/$m.gguf -t 8 -p 128 -n 32 -r 2 -o json > $o.json 2> $o.err &
pid=$!; hwm=0; n=0
while kill -0 $pid 2>/dev/null; do
  h=$(grep VmHWM /proc/$pid/status 2>/dev/null | tr -s ' ' | cut -d' ' -f2); [ -n "$h" ] && hwm=$h
  n=$((n+1)); [ $n -gt 1500 ] && kill $pid && echo "timeout" >> $o.meta; sleep 1
done
wait $pid; echo "exit $?" >> $o.meta
echo "seconds $(( $(date +%s) - start ))" >> $o.meta; echo "peak_rss_kb $hwm" >> $o.meta; echo "temp_after $(temp)" >> $o.meta
