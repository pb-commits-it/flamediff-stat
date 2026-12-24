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

if [ -f "${ROOT}/scripts/check_svg.py" ]; then
  echo "==> [verify] SVG font embedding, label headroom and offline checks"
  uv run --no-project --python "${UV_PYTHON}" --with 'fonttools[woff]==4.56.0' python3 "${ROOT}/scripts/check_svg.py"
fi

echo "==> verify.sh: ALL CHECKS PASSED"
