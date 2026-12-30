#!/usr/bin/env bash
# Local CI: formatting, lints on the pinned MSRV and on stable, tests, release build.
set -euo pipefail

if [ -d "${HOME:-}/.cargo/bin" ]; then
  export PATH="${HOME}/.cargo/bin:${PATH}"
fi
if [ -d "${HOME:-}/.local/bin" ]; then
  export PATH="${HOME}/.local/bin:${PATH}"
fi

if [ -n "${CARGO_TARGET_DIR:-}" ]; then
  case "${CARGO_TARGET_DIR}" in
    /*) ;;
    *) CARGO_TARGET_DIR="${PWD%/}/${CARGO_TARGET_DIR}" ;;
  esac
  export CARGO_TARGET_DIR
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

echo "==> [verify] release build (${STABLE_TOOLCHAIN}, remapped builder paths)"
CARGO_HOME_EFF="${CARGO_HOME:-${HOME:+${HOME}/.cargo}}"
RUSTUP_HOME_EFF="${RUSTUP_HOME:-${HOME:+${HOME}/.rustup}}"
ROOT_REAL="$(pwd -P)"
ENC_FLAGS="$(python3 - "${ROOT}" "${ROOT_REAL}" "${CARGO_HOME_EFF}" "${RUSTUP_HOME_EFF}" "${HOME:-}" <<'PY'
import os, sys
root, root_real, cargo_home, rustup_home, home = sys.argv[1:6]
if os.environ.get("CARGO_ENCODED_RUSTFLAGS"):
    flags = os.environ["CARGO_ENCODED_RUSTFLAGS"].split("\x1f")
elif os.environ.get("RUSTFLAGS"):
    flags = os.environ["RUSTFLAGS"].split()
else:
    flags = []
# rustc applies the last matching --remap-path-prefix; broadest prefixes go first.
pairs = []
if home:
    pairs.append((home, "/build"))
if rustup_home:
    pairs.append((rustup_home, "/rustup"))
if cargo_home:
    pairs.append((cargo_home, "/cargo"))
pairs.append((root, "/src"))
if root_real and root_real != root:
    pairs.append((root_real, "/src"))
for src, dst in pairs:
    flags.append(f"--remap-path-prefix={src}={dst}")
sys.stdout.write("\x1f".join(flags))
PY
)"
env -u RUSTFLAGS CARGO_ENCODED_RUSTFLAGS="${ENC_FLAGS}" \
  cargo "+${STABLE_TOOLCHAIN}" build --locked --release

BIN="${CARGO_TARGET_DIR:-${ROOT}/target}/release/flamediff-stat"
[ -x "${BIN}" ] || { echo "FAIL: release binary not found at ${BIN}" >&2; exit 1; }

echo "==> [verify] release binary: check no embedded builder paths"
CHECK_ARGS=(--forbid-prefix "${ROOT}")
if [ "${ROOT_REAL}" != "${ROOT}" ]; then
  CHECK_ARGS+=(--forbid-prefix "${ROOT_REAL}")
fi
if [ -n "${CARGO_HOME_EFF}" ]; then
  CHECK_ARGS+=(--forbid-prefix "${CARGO_HOME_EFF}")
fi
if [ -n "${RUSTUP_HOME_EFF}" ]; then
  CHECK_ARGS+=(--forbid-prefix "${RUSTUP_HOME_EFF}")
fi
if [ -n "${HOME:-}" ]; then
  CHECK_ARGS+=(--forbid-prefix "${HOME}")
fi
python3 "${ROOT}/scripts/check_binary_paths.py" "${BIN}" "${CHECK_ARGS[@]}"

echo "==> [verify] SVG: render from the recorded corpus, check fonts, label headroom, offline"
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
