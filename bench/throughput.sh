#!/usr/bin/env bash
# End-to-end cost of `compare` on raw `perf script` text (not the folded corpus): 10 baseline vs
# 10 candidate runs of the holdout recording (bench/record.sh with ROUNDS=3000), release build,
# default settings (B = 2000). Five warm-cache repetitions; prints wall time and peak RSS of each.
# Usage: bench/throughput.sh [corpus/perf dir] > results.txt
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIR="${1:-${ROOT}/bench/out/holdout/corpus/perf}"
BIN="${BIN:-${CARGO_TARGET_DIR:-${ROOT}/target}/release/flamediff-stat}"
BASE=("${DIR}"/base-0[1-9].perf "${DIR}"/base-10.perf)
CAND=("${DIR}"/slow10-0[1-9].perf "${DIR}"/slow10-10.perf)
bytes=$(cat "${BASE[@]}" "${CAND[@]}" | wc -c)
echo "inputs: ${#BASE[@]} + ${#CAND[@]} perf script files, ${bytes} bytes"
echo "load: $(cut -d' ' -f1-3 /proc/loadavg)"
"${BIN}" compare -b "${BASE[@]}" -c "${CAND[@]}" --json /tmp/fds-throughput.json >/dev/null || [ $? -eq 1 ]
grep -o '"nodes": [0-9]*, "tested": [0-9]*' /tmp/fds-throughput.json
rm -f /tmp/fds-throughput.json
for i in 1 2 3 4 5; do
  /usr/bin/time -f "run ${i}: wall %e s, peak RSS %M KiB" "${BIN}" compare -b "${BASE[@]}" -c "${CAND[@]}" >/dev/null 2>/tmp/fds-time.txt || true
  tail -1 /tmp/fds-time.txt
done
rm -f /tmp/fds-time.txt
