#!/usr/bin/env bash
# README figures: differential icicles and flamegraphs rendered from the holdout corpus.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${BIN:-${CARGO_TARGET_DIR:-${ROOT}/target}/release/flamediff-stat}"
H="${ROOT}/bench/holdout"
A="${OUT_DIR:-${ROOT}/assets}"
mkdir -p "${A}"

run_allow_reg() {
  local rc=0
  "$@" >/dev/null || rc=$?
  if [ "${rc}" -ne 0 ] && [ "${rc}" -ne 1 ]; then
    echo "FAIL: command exited with ${rc}: $*" >&2
    exit "${rc}"
  fi
}

for theme in light dark; do
  run_allow_reg "${BIN}" compare -b "${H}"/perf/base-*.folded -c "${H}"/perf/slow10-*.folded \
    --svg "${A}/perf-slow10-${theme}.svg" --theme "${theme}"
  run_allow_reg "${BIN}" compare -b "${H}"/perf/base-*.folded -c "${H}"/perf/slow10-*.folded \
    --svg "${A}/perf-slow10-flamegraph-${theme}.svg" --layout flamegraph --theme "${theme}"
  run_allow_reg "${BIN}" compare -b "${H}"/pprof/base-*.pb.gz -c "${H}"/pprof/slow10-*.pb.gz \
    --svg "${A}/pprof-slow10-${theme}.svg" --theme "${theme}"
  run_allow_reg "${BIN}" compare -b "${H}"/pyspy/base-0*.folded "${H}"/pyspy/base-10.folded \
    -c "${H}"/pyspy/base-1[1-9].folded "${H}"/pyspy/base-20.folded \
    --svg "${A}/pyspy-aa-${theme}.svg" --theme "${theme}"
done
ls -la "${A}"/*.svg
