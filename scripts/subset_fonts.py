"""Subset IBM Plex Mono (OFL-1.1) to the characters the SVG renderer uses, rename the family to
"FD Mono" (a modified version under the OFL) and write WOFF2 files
to assets/fonts. Usage: uv run --no-project --with 'fonttools[woff]==4.56.0' python3
scripts/subset_fonts.py <dir with ibm-plex-mono-latin-{400,600}-normal.woff2>"""

import sys
from pathlib import Path

from fontTools import subset

# Printable ASCII plus the few symbols the renderer emits.
UNICODES = list(range(0x20, 0x7F)) + [0x00B7, 0x00B1, 0x00D7, 0x2026, 0x203A, 0x2212]

src = Path(sys.argv[1])
dst = Path(__file__).resolve().parent.parent / "assets" / "fonts"
for weight in ("400", "600"):
    opts = subset.Options()
    opts.flavor = "woff2"
    opts.layout_features = ["kern", "tnum"]
    opts.name_IDs = ["*"]
    opts.notdef_outline = True
    font = subset.load_font(str(src / f"ibm-plex-mono-latin-{weight}-normal.woff2"), opts)
    s = subset.Subsetter(opts)
    s.populate(unicodes=UNICODES)
    s.subset(font)
    # A subset is a modified version under the OFL, so it carries its own family name.
    for rec in font["name"].names:
        if rec.nameID in (1, 3, 4, 6, 16, 17):
            text = rec.toUnicode().replace("IBM Plex Mono", "FD Mono").replace("IBMPlexMono", "FDMono")
            rec.string = text
    out = dst / f"ibm-plex-mono-{weight}-subset.woff2"
    subset.save_font(font, str(out), opts)
    print(out.name, out.stat().st_size, "bytes")
