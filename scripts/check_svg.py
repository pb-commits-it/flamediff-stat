"""Offline verifier for SVGs written by `flamediff-stat compare --svg`.

Runs with pure Python stdlib by default (zero external packages required). Automatically uses
`fontTools.ttLib.TTFont` for exact per-glyph advance metrics when installed (or fails closed when
`--require-fonttools` is specified and `fontTools` is unavailable).

Checks:
- No `<script>`, external URLs (`https?://`), `href=`, or `@import`.
- Both embedded WOFF2 faces (weights 400 and 600) match their pinned SHA-256 digests and pass
  WOFF2 binary header validation; when `--fonts-dir` is given, on-disk `.woff2` files are also
  checked against those pinned digests.
- Renderer-emitted chrome strings stay strictly inside `UNICODES` (parsed from
  `scripts/subset_fonts.py` via `ast`).
- Frame labels keep >= 8% free headroom using `max(0.6, 1233/2048) em` for embedded glyphs and a
  conservative `1.05 em` advance for non-subset user frame characters.
- Header, legend, table, and footer texts stay inside the viewBox margin (`W - 24 + 0.5`).

Usage:
  python3 -I -B scripts/check_svg.py [--fonts-dir assets/fonts] [--require-fonttools] <file.svg>...
"""

import argparse
import ast
import base64
import hashlib
import io
import re
import struct
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

try:
    from fontTools.ttLib import TTFont
except ImportError:
    TTFont = None

NS = {"s": "http://www.w3.org/2000/svg"}
EMBEDDED_ADVANCE = 0.6
DEJAVU_MONO_ADVANCE = 1233 / 2048  # em, DejaVu Sans Mono
FALLBACK_NON_SUBSET_ADVANCE = 1.05  # conservative em for non-subset user frame chars
HEADROOM = 0.08

# Pinned SHA-256 digests of the embedded FD Mono (IBM Plex Mono subset) WOFF2 font faces.
EXPECTED_FONT_SHA256 = {
    400: "731ba070b991483d2388dacd41118e9ce5feae37cd4952375c7518ebba500433",
    600: "1ebbf02d9787a05b7146de7931cd8f701a0d333e94fbb04aa2c408482ab2fc44",
}


def load_subset_unicodes() -> set[int]:
    """Parse `UNICODES` from `scripts/subset_fonts.py` via `ast` without executing it."""
    subset_py = Path(__file__).resolve().parent / "subset_fonts.py"
    tree = ast.parse(subset_py.read_text(encoding="utf-8"), filename=str(subset_py))

    def eval_expr(node: ast.AST) -> list[int]:
        if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add):
            return eval_expr(node.left) + eval_expr(node.right)
        if isinstance(node, ast.List):
            vals: list[int] = []
            for elt in node.elts:
                if not isinstance(elt, ast.Constant) or not isinstance(elt.value, int):
                    raise SystemExit(f"FAIL: non-integer element in UNICODES in {subset_py}")
                vals.append(elt.value)
            return vals
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Name):
            if node.func.id == "list" and len(node.args) == 1:
                return eval_expr(node.args[0])
            if node.func.id == "range" and len(node.args) == 2:
                a, b = node.args
                if (
                    isinstance(a, ast.Constant)
                    and isinstance(b, ast.Constant)
                    and isinstance(a.value, int)
                    and isinstance(b.value, int)
                ):
                    return list(range(a.value, b.value))
        raise SystemExit(f"FAIL: unsupported AST expression in UNICODES in {subset_py}")

    for stmt in tree.body:
        if isinstance(stmt, ast.Assign):
            for tgt in stmt.targets:
                if isinstance(tgt, ast.Name) and tgt.id == "UNICODES":
                    return set(eval_expr(stmt.value))
    raise SystemExit(f"FAIL: UNICODES assignment not found in {subset_py}")


def validate_woff2_header(raw: bytes, label: str) -> None:
    if len(raw) < 48:
        raise SystemExit(f"FAIL: {label}: WOFF2 truncated ({len(raw)} bytes)")
    sig, flavor, length, num_tables, reserved, total_sfnt, total_comp = struct.unpack(
        ">4sIIHHII", raw[:24]
    )
    if sig != b"wOF2":
        raise SystemExit(f"FAIL: {label}: bad WOFF2 signature {sig!r}")
    if flavor != 0x00010000:
        raise SystemExit(f"FAIL: {label}: unexpected WOFF2 flavor 0x{flavor:08x}")
    if length != len(raw):
        raise SystemExit(f"FAIL: {label}: WOFF2 length {length} != actual {len(raw)}")
    if num_tables == 0:
        raise SystemExit(f"FAIL: {label}: WOFF2 numTables == 0")
    if reserved != 0:
        raise SystemExit(f"FAIL: {label}: WOFF2 reserved field {reserved} != 0")
    if total_sfnt == 0 or total_comp == 0:
        raise SystemExit(f"FAIL: {label}: WOFF2 zero sfnt/compressed size")


def verify_fonts_dir(fonts_dir: Path) -> None:
    for weight, want_sha in EXPECTED_FONT_SHA256.items():
        fpath = fonts_dir / f"ibm-plex-mono-{weight}-subset.woff2"
        if not fpath.is_file():
            raise SystemExit(f"FAIL: missing font file {fpath}")
        raw = fpath.read_bytes()
        got_sha = hashlib.sha256(raw).hexdigest()
        if got_sha != want_sha:
            raise SystemExit(
                f"FAIL: {fpath}: SHA-256 {got_sha} != pinned {want_sha}"
            )
        validate_woff2_header(raw, str(fpath))


def extract_fonts(svg_text: str, path: str, use_fonttools: bool) -> dict[int, object]:
    out: dict[int, object] = {}
    pat = r"font-weight:(\d+);src:url\(data:font/woff2;base64,([A-Za-z0-9+/=]+)\)"
    for m in re.finditer(pat, svg_text):
        weight = int(m.group(1))
        if weight not in EXPECTED_FONT_SHA256:
            raise SystemExit(f"FAIL: {path}: unexpected embedded font weight {weight}")
        raw = base64.b64decode(m.group(2))
        validate_woff2_header(raw, f"{path}[weight={weight}]")
        got_sha = hashlib.sha256(raw).hexdigest()
        want_sha = EXPECTED_FONT_SHA256[weight]
        if got_sha != want_sha:
            raise SystemExit(
                f"FAIL: {path}: embedded weight {weight} SHA-256 {got_sha} != pinned {want_sha}"
            )
        if use_fonttools:
            f = TTFont(io.BytesIO(raw))
            out[weight] = (f.getBestCmap(), f["head"].unitsPerEm, f["hmtx"])
        else:
            out[weight] = None
    if set(out) != {400, 600}:
        raise SystemExit(
            f"FAIL: {path}: expected embedded weights 400 and 600, got {sorted(out)}"
        )
    return out


def measure_width(
    text: str,
    size: float,
    subset_codes: set[int],
    tt_font: object,
    require_subset: bool,
) -> float:
    base_em = max(EMBEDDED_ADVANCE, DEJAVU_MONO_ADVANCE)
    w_est = 0.0
    for ch in text:
        cp = ord(ch)
        if cp in subset_codes:
            w_est += base_em * size
        else:
            if require_subset:
                raise SystemExit(
                    f"FAIL: renderer chrome glyph {ch!r} (U+{cp:04X}) outside embedded subset"
                )
            w_est += FALLBACK_NON_SUBSET_ADVANCE * size
    if tt_font is not None:
        cmap, upm, hmtx = tt_font
        w_tt = 0.0
        for ch in text:
            cp = ord(ch)
            g = cmap.get(cp)
            if g is not None:
                w_tt += hmtx[g][0] / upm * size
            else:
                if require_subset:
                    raise SystemExit(
                        f"FAIL: glyph {ch!r} (U+{cp:04X}) missing from embedded WOFF2 cmap"
                    )
                w_tt += FALLBACK_NON_SUBSET_ADVANCE * size
        return max(w_est, w_tt)
    return w_est


def check(path: str, subset_codes: set[int], use_fonttools: bool) -> None:
    txt = Path(path).read_text(encoding="utf-8")
    body = re.sub(r"data:font/woff2;base64,[A-Za-z0-9+/=]+", "", txt).replace(
        'xmlns="http://www.w3.org/2000/svg"', ""
    )
    if re.search(r"https?://|<script|href=|@import", body, re.IGNORECASE):
        raise SystemExit(f"FAIL: {path}: external reference or script")

    f = extract_fonts(txt, path, use_fonttools)
    root = ET.fromstring(txt)
    vb_attr = root.get("viewBox")
    if not vb_attr:
        raise SystemExit(f"FAIL: {path}: missing viewBox")
    vb = [float(v) for v in vb_attr.split()]
    if len(vb) != 4:
        raise SystemExit(f"FAIL: {path}: invalid viewBox {vb_attr!r}")
    width_px = vb[2]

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
        adv = measure_width(s, 11.0, subset_codes, f[400], require_subset=False)
        room = (rx + rw - (tx + adv)) / rw
        min_room = min(min_room, room)
        if room < HEADROOM:
            raise SystemExit(
                f"FAIL: {path}: label {s!r} leaves {room:.1%} of {rw:.1f}px (< 8%)"
            )
        labels += 1

    others = 0
    for t in root.iter(f"{{{NS['s']}}}text"):
        cls = (t.get("class") or "").split()
        if not cls or cls[0] not in ("h", "m", "k", "t", "t2"):
            continue
        size = 15.0 if "h" in cls else (10.0 if "k" in cls else 11.0)
        weight = 600 if "h" in cls else 400
        x = float(t.get("x"))
        s = t.text or ""
        # Findings-table path column (`class="t"` without `num`) carries user frame names.
        is_user_path_cell = cls == ["t"]
        end = x + measure_width(
            s, size, subset_codes, f[weight], require_subset=not is_user_path_cell
        )
        if end > width_px - 24.0 + 0.5:
            raise SystemExit(
                f"FAIL: {path}: text {s[:40]!r} ends at {end:.1f} beyond {width_px - 24.0}"
            )
        others += 1

    mode = "fontTools+pinned" if use_fonttools else "stdlib+pinned"
    print(
        f"    {path}: {labels} frame labels (min headroom {min_room:.1%}), "
        f"{others} other texts inside, fonts 400+600 verified ({mode})"
    )


def main(argv: list[str]) -> None:
    parser = argparse.ArgumentParser(description="Verify flamediff-stat SVG artifacts offline.")
    parser.add_argument(
        "--fonts-dir",
        type=Path,
        default=None,
        help="Optional directory containing on-disk WOFF2 subset files to verify against pinned SHA-256.",
    )
    parser.add_argument(
        "--require-fonttools",
        action="store_true",
        help="Fail closed if fontTools is not importable.",
    )
    parser.add_argument("svgs", nargs="+", help="SVG files to verify.")
    args = parser.parse_args(argv)

    use_fonttools = TTFont is not None
    if args.require_fonttools and not use_fonttools:
        raise SystemExit("FAIL: --require-fonttools requested but fontTools is not installed")

    if args.fonts_dir is not None:
        verify_fonts_dir(args.fonts_dir)

    subset_codes = load_subset_unicodes()
    for p in args.svgs:
        check(p, subset_codes, use_fonttools)


if __name__ == "__main__":
    main(sys.argv[1:])
