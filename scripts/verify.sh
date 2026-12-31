#!/usr/bin/env bash
# Offline local CI: syntax checks, formatting, clippy & tests on MSRV and stable,
# remapped release build, SVG/JSON/SARIF/multi verification, and asset reproducibility.
set -euo pipefail
export CDPATH=''
export CARGO_BUILD_JOBS=2 RAYON_NUM_THREADS=2 RUST_TEST_THREADS=2 MAKEFLAGS=-j2
export RUSTUP_AUTO_INSTALL=0 CARGO_NET_OFFLINE=true LC_ALL=C
unset RUSTUP_TOOLCHAIN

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

if [ -e "${ROOT}/.github" ]; then
  echo "FAIL: .github must not exist (CI is local: scripts/verify.sh + scripts/security.sh)" >&2
  exit 1
fi

if [ "${VERIFY_STRICT_TREE:-0}" = "1" ]; then
  echo "==> [verify] strict top-level tree check"
  python3 -I -B - "${ROOT}" <<'PY'
import sys
from pathlib import Path

root = Path(sys.argv[1])
allowed = {
    ".git",
    ".gitignore",
    "Cargo.lock",
    "Cargo.toml",
    "LICENSE",
    "README.md",
    "assets",
    "bench",
    "examples",
    "scripts",
    "src",
    "tests",
    "tools",
}
unexpected = []
for entry in sorted(root.iterdir(), key=lambda p: p.name):
    if entry.name not in allowed:
        unexpected.append(entry.name)
if unexpected:
    raise SystemExit(f"FAIL: unexpected top-level entries: {unexpected}")
print(f"    strict tree OK ({len(allowed) - 1} allowed project entries)")
PY
fi

echo "==> [verify] shell script syntax (bash -n)"
mapfile -t SH_FILES < <(find "${ROOT}/scripts" "${ROOT}/bench" "${ROOT}/tools" -type f -name '*.sh' | sort)
if [ "${#SH_FILES[@]}" -eq 0 ]; then
  echo "FAIL: no shell scripts discovered" >&2
  exit 1
fi
for shf in "${SH_FILES[@]}"; do
  bash -n "${shf}" </dev/null
done
echo "    bash -n OK (${#SH_FILES[@]} scripts)"

echo "==> [verify] rustfmt (${STABLE_TOOLCHAIN})"
cargo "+${STABLE_TOOLCHAIN}" fmt --all -- --check </dev/null

for TC in "${MSRV_TOOLCHAIN}" "${STABLE_TOOLCHAIN}"; do
  echo "==> [verify] clippy (${TC})"
  cargo "+${TC}" clippy --locked --all-targets -- -D warnings </dev/null
  echo "==> [verify] tests (${TC})"
  cargo "+${TC}" test --locked --all-targets </dev/null
  cargo "+${TC}" test --locked --doc </dev/null
done

echo "==> [verify] release build (${STABLE_TOOLCHAIN}, remapped builder paths)"
CARGO_HOME_EFF="${CARGO_HOME:-${HOME:+${HOME}/.cargo}}"
RUSTUP_HOME_EFF="${RUSTUP_HOME:-${HOME:+${HOME}/.rustup}}"
ROOT_REAL="$(pwd -P)"
ENC_FLAGS="$(python3 -I -B - "${ROOT}" "${ROOT_REAL}" "${CARGO_HOME_EFF}" "${RUSTUP_HOME_EFF}" "${HOME:-}" <<'PY'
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
  cargo "+${STABLE_TOOLCHAIN}" build --locked --release </dev/null

BIN="${CARGO_TARGET_DIR:-${ROOT}/target}/release/flamediff-stat"
if [ ! -x "${BIN}" ]; then
  echo "FAIL: release binary not found at ${BIN}" >&2
  exit 1
fi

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
python3 -I -B "${ROOT}/scripts/check_binary_paths.py" "${BIN}" "${CHECK_ARGS[@]}" </dev/null

run_allow_reg() {
  local rc=0
  "$@" >/dev/null || rc=$?
  if [ "${rc}" -ne 0 ] && [ "${rc}" -ne 1 ]; then
    echo "FAIL: command exited with ${rc}: $*" >&2
    exit "${rc}"
  fi
}

echo "==> [verify] SVG, JSON v1/v2, SARIF 2.1.0, and multi-metric offline checks"
SVG_TMP="$(mktemp -d)"
trap 'rm -rf "${SVG_TMP}"' EXIT
C="${ROOT}/bench/corpus"

for theme in light dark; do
  run_allow_reg "${BIN}" compare -b "${C}"/perf/base-*.folded -c "${C}"/perf/slow10-*.folded \
    --svg "${SVG_TMP}/perf-${theme}.svg" --theme "${theme}"
  run_allow_reg "${BIN}" compare -b "${C}"/perf/base-*.folded -c "${C}"/perf/slow10-*.folded \
    --svg "${SVG_TMP}/perf-flamegraph-${theme}.svg" --layout flamegraph --theme "${theme}"
  run_allow_reg "${BIN}" compare -b "${C}"/pprof/base-*.pb.gz -c "${C}"/pprof/slow10-*.pb.gz \
    --svg "${SVG_TMP}/pprof-${theme}.svg" --theme "${theme}"
  run_allow_reg "${BIN}" compare -b "${C}"/pyspy/base-0*.folded -c "${C}"/pyspy/base-1*.folded \
    --svg "${SVG_TMP}/pyspy-aa-${theme}.svg" --theme "${theme}"
done

run_allow_reg "${BIN}" compare -b "${C}"/perf/base-*.folded -c "${C}"/perf/slow10-*.folded \
  --json "${SVG_TMP}/compare-v1.json"
run_allow_reg "${BIN}" compare -b "${C}"/perf/base-*.folded -c "${C}"/perf/slow10-*.folded \
  --ci-method bca --json-schema 2 --json "${SVG_TMP}/compare-v2.json" \
  --sarif "${SVG_TMP}/compare.sarif" --sarif-artifact-uri "bench/workload-rs/src/main.rs"
run_allow_reg "${BIN}" multi -b "${C}"/pprof/base-*.pb.gz -c "${C}"/pprof/slow10-*.pb.gz \
  --all-metrics --fdr by --json "${SVG_TMP}/multi.json" --sarif "${SVG_TMP}/multi.sarif"

python3 -I -B "${ROOT}/scripts/check_svg.py" --fonts-dir "${ROOT}/assets/fonts" "${SVG_TMP}"/*.svg </dev/null

echo "==> [verify] check committed assets/*.svg byte-for-byte reproducibility"
OUT_DIR="${SVG_TMP}/assets" BIN="${BIN}" "${ROOT}/bench/make_assets.sh" </dev/null
mapfile -t COMMITTED_SVGS < <(find "${ROOT}/assets" -maxdepth 1 -type f -name '*.svg' | sort)
if [ "${#COMMITTED_SVGS[@]}" -ne 8 ]; then
  echo "FAIL: expected 8 committed SVG plates in assets/, found ${#COMMITTED_SVGS[@]}" >&2
  exit 1
fi
for committed in "${COMMITTED_SVGS[@]}"; do
  base_name="$(basename "${committed}")"
  fresh="${SVG_TMP}/assets/${base_name}"
  if [ ! -f "${fresh}" ]; then
    echo "FAIL: make_assets.sh did not render ${base_name}" >&2
    exit 1
  fi
  if cmp -s "${committed}" "${fresh}"; then
    :
  else
    echo "FAIL: committed assets/${base_name} differs from fresh make_assets.sh render" >&2
    exit 1
  fi
done
python3 -I -B "${ROOT}/scripts/check_svg.py" --fonts-dir "${ROOT}/assets/fonts" "${COMMITTED_SVGS[@]}" </dev/null

echo "==> [verify] validate JSON v1/v2 and structural SARIF 2.1.0"
python3 -I -B - "${SVG_TMP}/compare-v1.json" "${SVG_TMP}/compare-v2.json" "${SVG_TMP}/multi.json" \
  "${SVG_TMP}/compare.sarif" "${SVG_TMP}/multi.sarif" <<'PY'
import json, math, sys
from pathlib import Path

def reject_const(c):
    raise SystemExit(f"FAIL: non-finite JSON constant: {c}")

def load(p):
    return json.loads(Path(p).read_text("utf-8"), parse_constant=reject_const)

def check_finite(obj):
    if isinstance(obj, float):
        if not math.isfinite(obj):
            raise SystemExit(f"FAIL: non-finite float {obj}")
    elif isinstance(obj, list):
        for x in obj:
            check_finite(x)
    elif isinstance(obj, dict):
        for v in obj.values():
            check_finite(v)

v1 = load(sys.argv[1])
if v1.get("schema") != 1:
    raise SystemExit(f"FAIL: compare-v1 schema={v1.get('schema')!r}")

v2 = load(sys.argv[2])
if v2.get("schema") != 2 or v2.get("kind") != "compare" or "gate" not in v2:
    raise SystemExit("FAIL: compare-v2 invalid header/gate")

mj = load(sys.argv[3])
if mj.get("schema") != 2 or mj.get("kind") != "multi" or len(mj.get("channels", [])) < 2:
    raise SystemExit("FAIL: multi.json invalid schema/channels")

for sarif_path in (sys.argv[4], sys.argv[5]):
    doc = load(sarif_path)
    check_finite(doc)
    if doc.get("version") != "2.1.0":
        raise SystemExit(f"FAIL: {sarif_path}: version != 2.1.0")
    runs = doc.get("runs", [])
    if len(runs) != 1:
        raise SystemExit(f"FAIL: {sarif_path}: expected 1 run")
    driver = runs[0].get("tool", {}).get("driver", {})
    if driver.get("name") != "flamediff-stat":
        raise SystemExit(f"FAIL: {sarif_path}: bad driver name")
    rule_ids = [r.get("id") for r in driver.get("rules", [])]
    for res in runs[0].get("results", []):
        rid = res.get("ruleId")
        ridx = res.get("ruleIndex")
        if rid not in rule_ids or ridx is None or rule_ids[ridx] != rid:
            raise SystemExit(f"FAIL: {sarif_path}: bad ruleId/ruleIndex {rid!r}/{ridx!r}")
        if res.get("level") not in ("note", "warning", "error"):
            raise SystemExit(f"FAIL: {sarif_path}: bad level {res.get('level')!r}")
        if not res.get("message", {}).get("text"):
            raise SystemExit(f"FAIL: {sarif_path}: empty message.text")
        if "stacks" in res:
            frames = res["stacks"][0].get("frames", [])
            if not frames:
                raise SystemExit(f"FAIL: {sarif_path}: empty frames array")
print("    JSON v1/v2 and SARIF 2.1.0 structural validation OK")
PY

if [ "${VERIFY_BENCH:-0}" = "1" ]; then
  "${ROOT}/bench/large_profile_bench.sh" </dev/null
fi

echo "==> verify.sh: ALL CHECKS PASSED"
