#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TC="${ROOT}/.toolchain"
BIN_DIR="${TC}/bin"
mkdir -p "${BIN_DIR}"

MODE="${1:-security}"

GITLEAKS_URL="https://github.com/gitleaks/gitleaks/releases/download/v8.30.1/gitleaks_8.30.1_linux_x64.tar.gz"
GITLEAKS_TAR_SHA="551f6fc83ea457d62a0d98237cbad105af8d557003051f41f3e7ca7b3f2470eb"
GITLEAKS_BIN_SHA="88f91962aa2f93ac6ab281d553b9e125f5197bbbce38f9f2437f7299c32e5509"

CARGO_AUDIT_URL="https://github.com/rustsec/rustsec/releases/download/cargo-audit%2Fv0.23.0/cargo-audit-x86_64-unknown-linux-musl-v0.23.0.tgz"
CARGO_AUDIT_TAR_SHA="4f01c74ed84b2dffd0b1d37012a62cdf2a92c96e25bdf8eec7fcc0d4d3eb7811"
CARGO_AUDIT_BIN_SHA="ae133cc7bdfc6d61d1f9d000da3259423f1a232e6275e9ade45b4b4c67207b64"

CLEANUP_DIRS=()
cleanup() {
  for d in "${CLEANUP_DIRS[@]:-}"; do
    if [ -n "${d}" ] && [ -d "${d}" ]; then
      rm -rf "${d}"
    fi
  done
}
trap cleanup EXIT

download_verified() {
  local url="$1"
  local expected_sha="$2"
  local dest="$3"
  curl -fsSL --retry 3 --retry-delay 2 -o "${dest}" "${url}"
  printf '%s  %s\n' "${expected_sha}" "${dest}" | sha256sum --strict -c - >/dev/null
}

bin_hash_matches() {
  local path="$1"
  local expected_sha="$2"
  [ -x "${path}" ] && printf '%s  %s\n' "${expected_sha}" "${path}" | sha256sum --strict -c - >/dev/null 2>&1
}

install_gitleaks() {
  local bin="${BIN_DIR}/gitleaks"
  if bin_hash_matches "${bin}" "${GITLEAKS_BIN_SHA}"; then
    return 0
  fi
  local existing
  if existing="$(command -v gitleaks 2>/dev/null || true)" && [ -n "${existing}" ] && bin_hash_matches "${existing}" "${GITLEAKS_BIN_SHA}"; then
    cp -f "${existing}" "${bin}"
    chmod +x "${bin}"
    return 0
  fi
  local tmp
  tmp="$(mktemp -d)"
  CLEANUP_DIRS+=("${tmp}")
  download_verified "${GITLEAKS_URL}" "${GITLEAKS_TAR_SHA}" "${tmp}/gitleaks.tar.gz"
  local member
  member="$(tar -tzf "${tmp}/gitleaks.tar.gz" | grep -E '(^|/)gitleaks$' | head -n 1)"
  tar -xzf "${tmp}/gitleaks.tar.gz" -O "${member}" > "${tmp}/gitleaks"
  chmod +x "${tmp}/gitleaks"
  bin_hash_matches "${tmp}/gitleaks" "${GITLEAKS_BIN_SHA}"
  mv -f "${tmp}/gitleaks" "${bin}"
}

install_cargo_audit() {
  local bin="${BIN_DIR}/cargo-audit"
  if bin_hash_matches "${bin}" "${CARGO_AUDIT_BIN_SHA}"; then
    return 0
  fi
  local existing
  if existing="$(command -v cargo-audit 2>/dev/null || true)" && [ -n "${existing}" ] && bin_hash_matches "${existing}" "${CARGO_AUDIT_BIN_SHA}"; then
    cp -f "${existing}" "${bin}"
    chmod +x "${bin}"
    return 0
  fi
  local tmp
  tmp="$(mktemp -d)"
  CLEANUP_DIRS+=("${tmp}")
  download_verified "${CARGO_AUDIT_URL}" "${CARGO_AUDIT_TAR_SHA}" "${tmp}/cargo-audit.tgz"
  local member
  member="$(tar -tzf "${tmp}/cargo-audit.tgz" | grep -E '(^|/)cargo-audit$' | head -n 1)"
  tar -xzf "${tmp}/cargo-audit.tgz" -O "${member}" > "${tmp}/cargo-audit"
  chmod +x "${tmp}/cargo-audit"
  bin_hash_matches "${tmp}/cargo-audit" "${CARGO_AUDIT_BIN_SHA}"
  mv -f "${tmp}/cargo-audit" "${bin}"
}

case "${MODE}" in
  security)
    install_gitleaks
    install_cargo_audit
    ;;
  *)
    echo "Usage: $0 [security]" >&2
    exit 2
    ;;
esac
