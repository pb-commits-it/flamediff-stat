#!/usr/bin/env bash
# Local security checks: secret scanning (history + tree), dependency advisories, offline-asset rules.
set -euo pipefail

if [ -d "${HOME:-}/.cargo/bin" ]; then
  export PATH="${HOME}/.cargo/bin:${PATH}"
fi
if [ -n "${NODE_DIR:-}" ] && [ -d "${NODE_DIR}/bin" ]; then
  export PATH="${NODE_DIR}/bin:${PATH}"
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${ROOT}"

if [ -d "${ROOT}/.github/workflows" ]; then
  echo "FAIL: .github/workflows must not exist" >&2
  exit 1
fi

"${ROOT}/scripts/install_toolchain.sh" security
GITLEAKS="${ROOT}/.toolchain/bin/gitleaks"
CARGO_AUDIT="${ROOT}/.toolchain/bin/cargo-audit"

echo "==> [security] gitleaks: git history"
"${GITLEAKS}" git --redact --exit-code 1 --no-banner "${ROOT}"

echo "==> [security] gitleaks: working tree"
"${GITLEAKS}" dir --redact --exit-code 1 --no-banner "${ROOT}"

TMP="$(mktemp -d)"
trap 'rm -rf "${TMP}"' EXIT

echo "==> [security] gitleaks: SVGs with embedded fonts stripped"
python3 - "${ROOT}" "${TMP}" <<'PY'
import re, subprocess, sys
from pathlib import Path
root, dst = Path(sys.argv[1]), Path(sys.argv[2])
files = subprocess.check_output(["git", "-C", str(root), "ls-files", "*.svg"], text=True).split()
for i, rel in enumerate(files):
    txt = (root / rel).read_text("utf-8")
    txt = re.sub(r"data:font/woff2;base64,[A-Za-z0-9+/=]+", "data:font/woff2;base64,STRIPPED", txt)
    (dst / f"{i:04d}.xml").write_text(txt, "utf-8")
print(f"    {len(files)} tracked SVG file(s) staged")
PY
(cd "${TMP}" && "${GITLEAKS}" dir --redact --exit-code 1 --no-banner .)

echo "==> [security] cargo audit (RustSec advisory DB)"
"${CARGO_AUDIT}" audit --deny warnings

if [ -f "${ROOT}/tools/ui/package-lock.json" ]; then
  echo "==> [security] npm audit (tools/ui; runtime: --omit=dev, and the dev-only checker tree)"
  (cd "${ROOT}/tools/ui" && npm audit --omit=dev --audit-level=high && npm audit --include=dev --audit-level=high)
fi

echo "==> [security] static checks: private-key headers, home-directory paths, external references in SVG"
python3 - "${ROOT}" <<'PY'
import re, subprocess, sys
from pathlib import Path
root = Path(sys.argv[1])
binary = {".png", ".jpg", ".jpeg", ".webp", ".woff2", ".ttf", ".pb", ".data"}
key_re = re.compile(r"BEGIN (?:OPENSSH|RSA|EC|DSA|PGP|ENCRYPTED)? ?PRIVATE KEY")
home_re = re.compile(r"(?:/home/[a-z_][a-z0-9_-]*/|/Users/[A-Za-z]|C:\\Users\\)")
ext_re = re.compile(r"(?:url\(\s*['\"]?(?:https?:)?//|(?:href|src)=['\"](?:https?:)?//|@import|<script)", re.I)
hits = []
for rel in subprocess.check_output(["git", "-C", str(root), "ls-files"], text=True).splitlines():
    p = root / rel
    if not p.is_file() or p.suffix.lower() in binary:
        continue
    if p.suffix.lower() == ".gz":
        import gzip
        txt = gzip.decompress(p.read_bytes()).decode("utf-8", errors="ignore")
    else:
        txt = p.read_text("utf-8", errors="ignore")
    if p.suffix.lower() == ".svg":
        body = re.sub(r"data:font/woff2;base64,[A-Za-z0-9+/=]+", "", txt)
        body = re.sub(r'xmlns(?::\w+)?="[^"]*"', "", body)
        if ext_re.search(body):
            hits.append(f"{rel}: external reference or script in SVG")
    for n, line in enumerate(txt.splitlines(), 1):
        if key_re.search(line):
            hits.append(f"{rel}:{n}: private key header")
        if home_re.search(line):
            hits.append(f"{rel}:{n}: home-directory path")
for h in hits:
    print("FAIL:", h, file=sys.stderr)
if hits:
    sys.exit(1)
print("    OK")
PY

echo "==> security.sh: ALL CHECKS PASSED"
