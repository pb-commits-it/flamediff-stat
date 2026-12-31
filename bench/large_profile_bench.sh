#!/usr/bin/env bash
# Opt-in large-profile streaming, multi-metric, SARIF, and SVG benchmark.
# Reports bytes, stacks, tree nodes, elapsed ms, and peak RSS (when /usr/bin/time is available).
set -euo pipefail
export CDPATH=''
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
export RAYON_NUM_THREADS="${RAYON_NUM_THREADS:-2}"
export RUST_TEST_THREADS="${RUST_TEST_THREADS:-2}"
export MAKEFLAGS="${MAKEFLAGS:--j2}"
export RUSTUP_AUTO_INSTALL=0
export CARGO_NET_OFFLINE=true
export LC_ALL=C

if [ -d "${HOME:-}/.cargo/bin" ]; then
  export PATH="${HOME}/.cargo/bin:${PATH}"
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${ROOT}"

STABLE_TOOLCHAIN="${STABLE_TOOLCHAIN:-stable}"
RUNS="${BENCH_RUNS:-10}"
STACKS="${BENCH_STACKS:-4000}"

BENCH_TMP="$(mktemp -d)"
trap 'rm -rf "${BENCH_TMP}"' EXIT

cargo "+${STABLE_TOOLCHAIN}" build --locked --offline --release --example bench_large </dev/null
BENCH_BIN="${CARGO_TARGET_DIR:-${ROOT}/target}/release/examples/bench_large"
if [ ! -x "${BENCH_BIN}" ]; then
  echo "FAIL: benchmark binary not found at ${BENCH_BIN}" >&2
  exit 1
fi

echo "==> [bench] running large-profile benchmark (${RUNS}v${RUNS}, ${STACKS} stacks/run)"
if [ -x /usr/bin/time ]; then
  /usr/bin/time -f "peak_rss_kib=%M elapsed_wall_s=%e" \
    "${BENCH_BIN}" "${BENCH_TMP}/data" --runs "${RUNS}" --stacks "${STACKS}" </dev/null
else
  "${BENCH_BIN}" "${BENCH_TMP}/data" --runs "${RUNS}" --stacks "${STACKS}" </dev/null
fi
