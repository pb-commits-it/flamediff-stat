#!/usr/bin/env bash
# Record the real profile corpora used by the experiments: for each source (perf, pprof, py-spy),
# RUNS runs of each variant (base, slow3, slow10), interleaved base/slow3/slow10 so slow drifts in
# host state hit every variant alike. Output: bench/out/corpus/<source>/<variant>-<NN>.<ext>.
# Requires Docker. perf runs with CAP_PERFMON inside an ubuntu:24.04 container.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${OUT_DIR:-${ROOT}/bench/out}"
RUNS="${RUNS:-20}"
# Pipeline rounds per run (Rust/Go, Python); the defaults give runs of roughly 1.5 s.
ROUNDS="${ROUNDS:-1500}"
PY_ROUNDS="${PY_ROUNDS:-80}"
SOURCES="${SOURCES:-perf pprof pyspy}"
UIDGID="$(id -u):$(id -g)"
mkdir -p "${OUT}/corpus"

if [ -d "${HOME:-}/.cargo/bin" ]; then
  export PATH="${HOME}/.cargo/bin:${PATH}"
fi

record_perf() {
  echo "==> perf: building workload variants"
  local bin="${OUT}/bin"
  mkdir -p "${bin}"
  for v in base slow3 slow10; do
    local feat=()
    [ "${v}" = base ] || feat=(--features "${v}")
    RUSTFLAGS="--remap-path-prefix=${ROOT}=/src" cargo build -q --release \
      --manifest-path "${ROOT}/bench/workload-rs/Cargo.toml" "${feat[@]}"
    mkdir -p "${bin}/${v}"
    local target="${CARGO_TARGET_DIR:-${ROOT}/bench/workload-rs/target}"
    cp "${target}/release/fds-workload" "${bin}/${v}/workload"
  done
  docker build -q -t flamediff-stat-perf -f "${ROOT}/bench/docker/perf.Dockerfile" "${ROOT}/bench/docker" >/dev/null
  mkdir -p "${OUT}/corpus/perf"
  docker run --rm --name flamediff-stat-rec-perf --cap-add PERFMON --security-opt seccomp=unconfined \
    -v "${bin}:/work:ro" -v "${OUT}/corpus/perf:/out" -e RUNS="${RUNS}" -e ROUNDS="${ROUNDS}" -e UIDGID="${UIDGID}" \
    flamediff-stat-perf bash -c '
      set -euo pipefail
      for i in $(seq -w 1 "${RUNS}"); do
        for v in base slow3 slow10; do
          perf record -q -F 999 -e cycles:u --call-graph dwarf,16384 -o /tmp/run.data -- /work/${v}/workload "${ROUNDS}" >/dev/null
          perf script --no-inline -i /tmp/run.data > /out/${v}-${i}.perf 2>/dev/null
        done
        perf script -i /tmp/run.data > /out/inline-slow10-${i}.perf 2>/dev/null || true
        [ "${i}" = "01" ] || rm -f /out/inline-slow10-${i}.perf
      done
      chown -R "${UIDGID}" /out'
}

record_pprof() {
  mkdir -p "${OUT}/corpus/pprof"
  docker run --rm --name flamediff-stat-rec-go --user "${UIDGID}" -e HOME=/tmp -e GOCACHE=/tmp/gocache \
    -e GOFLAGS=-trimpath -v "${ROOT}/bench/workload-go:/src:ro" -v "${OUT}/corpus/pprof:/out" \
    -e RUNS="${RUNS}" -e ROUNDS="${ROUNDS}" golang:1.24-bookworm bash -c '
      set -euo pipefail
      cd /src && go build -o /tmp/workload .
      for i in $(seq -w 1 "${RUNS}"); do
        for v in base slow3 slow10; do
          /tmp/workload -variant ${v} -rounds "${ROUNDS}" -cpuprofile /out/${v}-${i}.pb.gz >/dev/null 2>&1
        done
      done
      go tool pprof -traces /tmp/workload /out/base-01.pb.gz > /out/base-01.traces.txt 2>/dev/null'
}

record_pyspy() {
  mkdir -p "${OUT}/corpus/pyspy"
  docker run --rm --name flamediff-stat-rec-py --cap-add SYS_PTRACE \
    -v "${ROOT}/bench/workload-py:/src:ro" -v "${OUT}/corpus/pyspy:/out" -e RUNS="${RUNS}" -e PY_ROUNDS="${PY_ROUNDS}" -e UIDGID="${UIDGID}" \
    python:3.12-slim bash -c '
      set -euo pipefail
      pip install -q --disable-pip-version-check --root-user-action=ignore "py-spy==0.4.1" >/dev/null
      cd /src
      for i in $(seq -w 1 "${RUNS}"); do
        for v in base slow3 slow10; do
          # py-spy occasionally loses the race with its child ("No child process"); retry that run.
          for attempt in 1 2 3 4 5; do
            if py-spy record -r 250 -f raw -o /out/${v}-${i}.folded -- python workload.py --variant ${v} --rounds "${PY_ROUNDS}" >/dev/null 2>&1; then
              break
            fi
            [ "${attempt}" -lt 5 ] || { echo "py-spy failed 5 times" >&2; exit 1; }
          done
        done
      done
      chown -R "${UIDGID}" /out'
}

for s in ${SOURCES}; do
  case "${s}" in
    perf) record_perf ;;
    pprof) record_pprof ;;
    pyspy) record_pyspy ;;
    *) echo "unknown source ${s}" >&2; exit 2 ;;
  esac
done
echo "==> corpus written to ${OUT}/corpus"
