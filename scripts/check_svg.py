"""Check SVGs written by `flamediff-stat compare --svg`: both embedded WOFF2 faces decode and
cover every character used, every frame label keeps >= 8% of its frame free (real glyph advances
of the embedded font, and of DejaVu Sans Mono as the fallback metric), header, table and footer
text stay inside the drawing, and nothing references the network.

Usage: python3 scripts/check_svg.py <file.svg>...   (verify.sh renders fresh ones from the corpus)"""

import base64
import io
import re
import sys
import xml.etree.ElementTree as ET

from fontTools.ttLib import TTFont

NS = {"s": "http://www.w3.org/2000/svg"}
DEJAVU_MONO_ADVANCE = 1233 / 2048  # em, DejaVu Sans Mono
HEADROOM = 0.08


def fonts(svg_text):
    out = {}
    for m in re.finditer(r"font-weight:(\d+);src:url\(data:font/woff2;base64,([A-Za-z0-9+/=]+)\)", svg_text):
        f = TTFont(io.BytesIO(base64.b64decode(m.group(2))))
        cmap = f.getBestCmap()
        upm = f["head"].unitsPerEm
        hmtx = f["hmtx"]
        out[int(m.group(1))] = (cmap, upm, hmtx)
    return out


def width(text, size, font):
    cmap, upm, hmtx = font
    w = 0.0
    for ch in text:
        g = cmap.get(ord(ch))
        if g is None:
            raise SystemExit(f"FAIL: glyph for {ch!r} (U+{ord(ch):04X}) missing from embedded font")
        w += hmtx[g][0] / upm * size
    return w


def check(path):
    txt = open(path, encoding="utf-8").read()
    body = re.sub(r"data:font/woff2;base64,[A-Za-z0-9+/=]+", "", txt).replace('xmlns="http://www.w3.org/2000/svg"', "")
    if re.search(r"https?://|<script|href=|@import", body):
        raise SystemExit(f"FAIL: {path}: external reference or script")
    f = fonts(txt)
    if set(f) != {400, 600}:
        raise SystemExit(f"FAIL: {path}: expected embedded weights 400 and 600, got {sorted(f)}")
    root = ET.fromstring(txt)
    vb = [float(v) for v in root.get("viewBox").split()]
    W = vb[2]
    labels = 0
    min_room = 1.0
    for g in root.iter(f"{{{NS['s']}}}g"):
        if "f" not in (g.get("class") or "").split():
            continue
        rect = g.find("s:rect", NS)
        text = g.find("s:text", NS)
        if rect is None or text is None:
            continue
        rx, rw = float(rect.get("x")), float(rect.get("width"))
        tx = float(text.get("x"))
        s = text.text or ""
        for adv in (width(s, 11, f[400]), len(s) * DEJAVU_MONO_ADVANCE * 11):
            room = (rx + rw - (tx + adv)) / rw
            min_room = min(min_room, room)
            if room < HEADROOM:
                raise SystemExit(f"FAIL: {path}: label {s!r} leaves {room:.1%} of {rw:.1f}px")
        labels += 1
    others = 0
    for t in root.iter(f"{{{NS['s']}}}text"):
        cls = (t.get("class") or "").split()
        if not cls or cls[0] not in ("h", "m", "k", "t", "t2"):
            continue
        size = 15 if "h" in cls else (10 if "k" in cls else 11)
        weight = 600 if "h" in cls else 400
        x = float(t.get("x"))
        s = t.text or ""
        end = x + width(s, size, f[weight])
        if end > W - 24 + 0.5:
            raise SystemExit(f"FAIL: {path}: text {s[:40]!r} ends at {end:.1f} beyond {W - 24}")
        others += 1
    print(f"    {path}: {labels} frame labels (min headroom {min_room:.1%}), {others} other texts inside, fonts 400+600 embedded")


if __name__ == "__main__":
    if len(sys.argv) < 2:
        raise SystemExit("usage: check_svg.py <file.svg>...")
    for p in sys.argv[1:]:
        check(p)
