#!/usr/bin/env bash
# Static page showing the README figures, used only to verify them in a browser (axe, Lighthouse,
# overflow) under a strict CSP. One page per theme; no script.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT="$1"
mkdir -p "${OUT}"
cp "${ROOT}"/assets/*.svg "${OUT}/"
F400="$(base64 -w0 "${ROOT}/assets/fonts/ibm-plex-mono-400-subset.woff2")"
F600="$(base64 -w0 "${ROOT}/assets/fonts/ibm-plex-mono-600-subset.woff2")"
for theme in light dark; do
  if [ "${theme}" = light ]; then paper="#EDEBE6"; ink="#1B1B22"; ink3="#52525C"; rule="#BDBBB6"; focus="#D8432A";
  else paper="#0A1834"; ink="#E9E6DD"; ink3="#9FA8BC"; rule="#3A4766"; focus="#EE5C40"; fi
  cat > "${OUT}/gallery-${theme}.css" <<CSS
@font-face{font-family:"FD Mono";font-weight:400;font-display:block;src:url(data:font/woff2;base64,${F400}) format("woff2")}
@font-face{font-family:"FD Mono";font-weight:600;font-display:block;src:url(data:font/woff2;base64,${F600}) format("woff2")}
:root{color-scheme:${theme}}
html{background:${paper};color:${ink};font-family:"FD Mono","DejaVu Sans Mono",monospace;line-height:1.5}
body{margin:0;overflow-x:clip}
.skip{position:absolute;left:-9999px;top:0;background:${ink};color:${paper};min-height:44px;padding:0 14px;display:inline-flex;align-items:center}
.skip:focus{left:12px;top:12px}
:focus-visible{outline:2px solid ${focus};outline-offset:2px}
main{max-width:1248px;margin:0 auto;padding:24px}
h1{font-size:20px;font-weight:600;margin:8px 0 4px}
p{color:${ink3};font-size:14px;margin:0 0 24px;max-width:72ch}
figure{margin:0 0 40px;border-top:1px solid ${rule};padding-top:16px}
figure img{display:block;width:100%;height:auto}
figcaption{color:${ink3};font-size:13px;margin-top:8px}
CSS
  cat > "${OUT}/index-${theme}.html" <<HTML
<!doctype html>
<html lang="en" data-theme="${theme}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src 'self'; style-src 'self'; font-src data:; base-uri 'none'; form-action 'none'">
<meta name="description" content="Differential icicles written by flamediff-stat from recorded perf, pprof and py-spy profiles.">
<title>flamediff-stat figures</title>
<link rel="stylesheet" href="gallery-${theme}.css">
</head>
<body>
<a class="skip" href="#main">Skip to the figures</a>
<main id="main">
<h1>flamediff-stat figures</h1>
<p>Each figure is an SVG written by flamediff-stat from 20 baseline and 20 candidate runs of the holdout recording.</p>
<figure><img src="perf-slow10-${theme}.svg" width="1200" height="$(grep -o 'viewBox="0 0 1200 [0-9.]*' "${OUT}/perf-slow10-${theme}.svg" | awk '{print int($4)}')" alt="Differential icicle of the Rust workload under perf: the mix function is flagged as the regression origin."><figcaption>perf, Rust workload, 10% more mixing rounds in the candidate.</figcaption></figure>
<figure><img src="pprof-slow10-${theme}.svg" width="1200" height="$(grep -o 'viewBox="0 0 1200 [0-9.]*' "${OUT}/pprof-slow10-${theme}.svg" | awk '{print int($4)}')" alt="Differential icicle of the Go workload under runtime/pprof with the same change."><figcaption>pprof, Go workload, same change.</figcaption></figure>
<figure><img src="pyspy-aa-${theme}.svg" width="1200" height="$(grep -o 'viewBox="0 0 1200 [0-9.]*' "${OUT}/pyspy-aa-${theme}.svg" | awk '{print int($4)}')" alt="A/A comparison of two halves of the same Python runs: nothing is flagged."><figcaption>py-spy, Python workload, A/A: runs 1–10 against runs 11–20 of the same build.</figcaption></figure>
</main>
</body>
</html>
HTML
done
ls "${OUT}"
