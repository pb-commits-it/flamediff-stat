#!/usr/bin/env bash
# Convert the recorded corpus (bench/out/corpus, see record.sh) into the committed folded corpus
# (bench/corpus). Only perf's `+0x..` instruction offsets are removed (they make every address a
# distinct frame); symbols otherwise stay exactly as recorded (mangled, hashed, with line numbers),
# so normalization is measured by the experiments, not baked into the data.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${BIN:-${CARGO_TARGET_DIR:-${ROOT}/target}/release/flamediff-stat}"
SRC="${SRC:-${ROOT}/bench/out/corpus}"
DST="${DST:-${ROOT}/bench/corpus}"
# pprof files are already compact and are copied as recorded.
mkdir -p "${DST}/pprof"
cp "${SRC}"/pprof/*-[0-9][0-9].pb.gz "${DST}/pprof/"
for s in perf pyspy; do
  mkdir -p "${DST}/${s}"
  for f in "${SRC}/${s}"/base-*.* "${SRC}/${s}"/slow3-*.* "${SRC}/${s}"/slow10-*.*; do
    case "${f}" in *.traces.txt) continue ;; esac
    name="$(basename "${f}")"
    name="${name%%.*}"
    "${BIN}" fold --no-demangle --keep-hashes --keep-suffixes --keep-lines "${f}" > "${DST}/${s}/${name}.folded"
  done
done
echo "corpus: $(find "${DST}" -type f | wc -l) files, $(du -sh "${DST}" | cut -f1)"
