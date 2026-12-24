#!/usr/bin/env bash
# Run tools/ui/verify.mjs inside a clean ubuntu:24.04 container whose only font package is
# fonts-dejavu-core (plus its split-out fonts-dejavu-mono), so the figures must render with their
# embedded font. Chrome and Node come from the host, mounted read-only.
# Usage: CHROME_DIR=/opt/google/chrome NODE_DIR=<node install> tools/ui/container.sh <out-dir>
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT="$(mkdir -p "$1" && cd "$1" && pwd)"
: "${CHROME_DIR:?set CHROME_DIR to a directory containing the chrome binary}"
: "${NODE_DIR:?set NODE_DIR to a Node installation directory}"
[ -d "${ROOT}/tools/ui/node_modules/axe-core" ] || { echo "run: (cd tools/ui && npm ci --include=dev)" >&2; exit 2; }
"${ROOT}/tools/ui/make_gallery.sh" "${OUT}/gallery" >/dev/null
docker run --rm --name "flamediff-stat-ui-verify-$$" \
  -v "${ROOT}/tools/ui:/ui:ro" -v "${OUT}:/out" \
  -v "${CHROME_DIR}:/opt/chrome:ro" -v "${NODE_DIR}:/opt/node:ro" \
  -e CHROME_BIN=/opt/chrome/chrome -e HOME=/tmp \
  ubuntu:24.04 bash -euo pipefail -c '
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq >/dev/null
    apt-get install -y -qq --no-install-recommends fonts-dejavu-core fontconfig \
      libnss3 libatk1.0-0t64 libatk-bridge2.0-0t64 libcups2t64 libdrm2 libxkbcommon0 \
      libxcomposite1 libxdamage1 libxfixes3 libxrandr2 libgbm1 libpango-1.0-0 libcairo2 \
      libasound2t64 libxshmfence1 libdbus-1-3 libexpat1 >/dev/null
    FONT_PKGS=$(dpkg-query -W -f="\${Package}\n" | grep -E "^(fonts-|ttf-|xfonts-)" | sort | tr "\n" " ")
    ALLOWED=$( (echo fonts-dejavu-core; dpkg-query -W -f="\${Depends}\n" fonts-dejavu-core | tr "," "\n" | sed -E "s/[ (].*//;s/^ +//" | grep -E "^fonts-") | sort -u | tr "\n" " ")
    [ "${FONT_PKGS}" = "${ALLOWED}" ] || { echo "unexpected font packages: ${FONT_PKGS}" >&2; exit 1; }
    . /etc/os-release
    { echo "os: ${PRETTY_NAME}"; echo "font packages: ${FONT_PKGS}"; fc-list : family | sort -u; } > /out/container.txt
    /opt/node/bin/node /ui/verify.mjs --root /out/gallery --shots /out/shots --json /out/ui-verify.json
  '
echo "ui verify passed: ${OUT}/ui-verify.json"
