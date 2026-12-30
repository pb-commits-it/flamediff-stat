"""Check a compiled binary for embedded builder filesystem paths.

Usage: python3 scripts/check_binary_paths.py <binary> [--forbid-prefix <dir>]...
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

# Byte equivalent of scripts/security.sh home-directory static check.
HOME_RE = re.compile(rb"(?:/home/[a-z_][a-z0-9_-]*/|/Users/[A-Za-z]|C:\\Users\\)")


def normalize_prefixes(raw_prefixes: list[str]) -> list[bytes]:
    seen: set[bytes] = set()
    needles: list[bytes] = []
    for raw in raw_prefixes:
        stripped = raw.rstrip("/\\")
        if len(stripped) <= 1:
            continue
        needle = (stripped + "/").encode("utf-8")
        if needle not in seen:
            seen.add(needle)
            needles.append(needle)
    return needles


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        description="Verify that a compiled binary contains no embedded builder paths."
    )
    parser.add_argument("binary", help="Path to the compiled binary to inspect")
    parser.add_argument(
        "--forbid-prefix",
        action="append",
        default=[],
        metavar="DIR",
        help="Additional absolute directory prefix that must not appear in the binary",
    )
    args = parser.parse_args(argv)

    bin_path = Path(args.binary)
    if not bin_path.is_file():
        print(f"FAIL: binary not found: {bin_path}", file=sys.stderr)
        return 2

    data = bin_path.read_bytes()
    findings: list[tuple[str, int]] = []

    home_hits = len(HOME_RE.findall(data))
    if home_hits:
        findings.append(("generic-home-dir", home_hits))

    for idx, needle in enumerate(normalize_prefixes(args.forbid_prefix), start=1):
        count = data.count(needle)
        if count:
            findings.append((f"forbid-prefix#{idx}", count))

    if findings:
        summary = ", ".join(f"{label}={count}" for label, count in findings)
        total = sum(count for _, count in findings)
        print(
            f"FAIL: {bin_path} contains embedded builder paths ({summary}; total={total})",
            file=sys.stderr,
        )
        return 1

    print(f"OK: {bin_path} contains 0 embedded builder paths")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
