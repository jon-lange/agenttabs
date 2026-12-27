#!/bin/bash
name=$1 limit=$2; shift 2
out=$PWD/target/diagnose/$name; mkdir -p "$out"
nohup "$@" > "$out/output.txt" 2>&1 < /dev/null &
pid=$!
for ((i = 0; i < limit; i++)); do
  if ! kill -0 $pid 2>/dev/null; then wait $pid; code=$?; echo "ended with $code after about $i s"; tail -n 40 "$out/output.txt"; exit $code; fi
  if ((i % 5 == 0)); then { date; sysctl -n vm.loadavg; ps -ax | wc -l; memory_pressure -Q | tail -1; } >> "$out/pulse.txt"; fi
  sleep 1
done
echo "STILL RUNNING after $limit s"; tail -n 40 "$out/output.txt"
ps -axo pid,ppid,pgid,stat,etime,time,command | grep -E 'PID|agenttabs|chrome|cargo|/daemon-' | grep -v grep | cut -c1-200 | tee "$out/processes.txt"
for p in $(pgrep -f 'out/daemon-|deps/daemon-|debug/agenttabs'); do sample "$p" 1 -file "$out/sample-$p.txt" > /dev/null 2>&1 & done
sleep 6
tail -n 5 "$out/pulse.txt"
exit 1
