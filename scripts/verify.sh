#!/usr/bin/env bash
# Local CI: formatting, lints on the pinned MSRV and on stable, tests, release build.
set -euo pipefail

if [ -d "${HOME:-}/.cargo/bin" ]; then
  export PATH="${HOME}/.cargo/bin:${PATH}"
fi
if [ -d "${HOME:-}/.local/bin" ]; then
  export PATH="${HOME}/.local/bin:${PATH}"
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${ROOT}"

MSRV_TOOLCHAIN="${MSRV_TOOLCHAIN:-1.85.0}"
STABLE_TOOLCHAIN="${STABLE_TOOLCHAIN:-stable}"
export UV_PYTHON="${UV_PYTHON:-3.12}"

if [ -d "${ROOT}/.github/workflows" ]; then
  echo "FAIL: .github/workflows must not exist (CI is local: scripts/verify.sh + scripts/security.sh)" >&2
  exit 1
fi

echo "==> [verify] rustfmt (${STABLE_TOOLCHAIN})"
cargo "+${STABLE_TOOLCHAIN}" fmt --all -- --check

for TC in "${MSRV_TOOLCHAIN}" "${STABLE_TOOLCHAIN}"; do
  echo "==> [verify] clippy (${TC})"
  cargo "+${TC}" clippy --locked --all-targets -- -D warnings
  echo "==> [verify] tests (${TC})"
  cargo "+${TC}" test --locked --all-targets
  cargo "+${TC}" test --locked --doc
done

echo "==> [verify] release build (${STABLE_TOOLCHAIN})"
cargo "+${STABLE_TOOLCHAIN}" build --locked --release

echo "==> [verify] SVG: render from the recorded corpus, check fonts, label headroom, offline"
BIN="${CARGO_TARGET_DIR:-${ROOT}/target}/release/flamediff-stat"
SVG_TMP="$(mktemp -d)"
trap 'rm -rf "${SVG_TMP}"' EXIT
C="${ROOT}/bench/corpus"
for theme in light dark; do
  "${BIN}" compare -b "${C}"/perf/base-*.folded -c "${C}"/perf/slow10-*.folded \
    --svg "${SVG_TMP}/perf-${theme}.svg" --theme "${theme}" >/dev/null || [ $? -eq 1 ]
  "${BIN}" compare -b "${C}"/pprof/base-*.pb.gz -c "${C}"/pprof/slow10-*.pb.gz \
    --svg "${SVG_TMP}/pprof-${theme}.svg" --theme "${theme}" >/dev/null || [ $? -eq 1 ]
  "${BIN}" compare -b "${C}"/pyspy/base-0*.folded -c "${C}"/pyspy/base-1*.folded \
    --svg "${SVG_TMP}/pyspy-aa-${theme}.svg" --theme "${theme}" >/dev/null || [ $? -eq 1 ]
done
uv run --no-project --python "${UV_PYTHON}" --with 'fonttools[woff]==4.56.0' \
  python3 "${ROOT}/scripts/check_svg.py" "${SVG_TMP}"/*.svg
if [ -d "${ROOT}/assets" ]; then
  for f in "${ROOT}"/assets/*.svg; do
    [ -e "${f}" ] || continue
    uv run --no-project --python "${UV_PYTHON}" --with 'fonttools[woff]==4.56.0' python3 "${ROOT}/scripts/check_svg.py" "${f}"
  done
fi

echo "==> verify.sh: ALL CHECKS PASSED"
