#!/usr/bin/env bash
# README figures: differential icicles rendered by flamediff-stat itself from the holdout corpus.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${BIN:-${CARGO_TARGET_DIR:-${ROOT}/target}/release/flamediff-stat}"
H="${ROOT}/bench/holdout"
A="${ROOT}/assets"
for theme in light dark; do
  "${BIN}" compare -b "${H}"/perf/base-*.folded -c "${H}"/perf/slow10-*.folded \
    --svg "${A}/perf-slow10-${theme}.svg" --theme "${theme}" >/dev/null || [ $? -eq 1 ]
  "${BIN}" compare -b "${H}"/pprof/base-*.pb.gz -c "${H}"/pprof/slow10-*.pb.gz \
    --svg "${A}/pprof-slow10-${theme}.svg" --theme "${theme}" >/dev/null || [ $? -eq 1 ]
  "${BIN}" compare -b "${H}"/pyspy/base-0*.folded "${H}"/pyspy/base-10.folded \
    -c "${H}"/pyspy/base-1[1-9].folded "${H}"/pyspy/base-20.folded \
    --svg "${A}/pyspy-aa-${theme}.svg" --theme "${theme}" >/dev/null || [ $? -eq 1 ]
done
ls -la "${A}"/*.svg
