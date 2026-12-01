#!/usr/bin/env python3
"""Ensure `.rs`, `.slint`, and `.proto` files under `crates/` and `proto/` carry SPDX headers.

Usage:
  scripts/spdx-headers.py                # add missing headers to all files under crates/ and proto/
  scripts/spdx-headers.py --check        # fail if any file under crates/ or proto/ is missing a header
  scripts/spdx-headers.py --check --staged  # check only staged files (for git pre-commit hooks)
  scripts/spdx-headers.py [PATHS...]     # operate on specific files
"""

from __future__ import annotations

import argparse
import datetime
import subprocess
import sys
from pathlib import Path

COPYRIGHT_HOLDER = "LeafKVM Developers <i@kvm.rs>"
EXTENSIONS = {".rs", ".slint", ".proto"}
SCAN_ROOTS = ("crates", "proto")


def repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


def license_for(rel: Path) -> str:
    if rel.parts[:1] == ("proto",):
        return "0BSD"
    if rel.parts[:2] == ("crates", "slint-drm"):
        return "GPL-3.0-only"
    return "AGPL-3.0-only"


def make_header(rel: Path, year: int) -> str:
    lic = license_for(rel)
    return (
        f"// SPDX-FileCopyrightText: {year} {COPYRIGHT_HOLDER}\n"
        f"// SPDX-License-Identifier: {lic}\n\n"
    )


def has_spdx_header(text: str) -> bool:
    return "SPDX-License-Identifier:" in text[:500]


def is_managed(rel: Path) -> bool:
    return (
        len(rel.parts) >= 2
        and rel.parts[0] in SCAN_ROOTS
        and rel.suffix in EXTENSIONS
    )


def collect_files(root: Path, staged: bool, explicit: list[str]) -> list[Path]:
    if staged:
        out = subprocess.check_output(
            ["git", "diff", "--cached", "--name-only", "--diff-filter=ACM"],
            cwd=root,
            text=True,
        )
        candidates = [Path(line.strip()) for line in out.splitlines() if line.strip()]
    elif explicit:
        candidates = []
        for raw in explicit:
            p = Path(raw)
            if p.is_absolute():
                p = p.resolve().relative_to(root)
            candidates.append(p)
    else:
        candidates = []
        for base in SCAN_ROOTS:
            base_dir = root / base
            if not base_dir.exists():
                continue
            for p in sorted(base_dir.rglob("*")):
                if p.is_file():
                    candidates.append(p.relative_to(root))

    result: list[Path] = []
    for rel in candidates:
        full = root / rel
        if full.is_file() and is_managed(rel):
            result.append(rel)
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--check",
        action="store_true",
        help="Check for missing SPDX headers without modifying files.",
    )
    parser.add_argument(
        "--staged",
        action="store_true",
        help="Only inspect git-staged files (added/copied/modified).",
    )
    parser.add_argument(
        "--year",
        type=int,
        default=datetime.date.today().year,
        help="Copyright year to use when inserting headers (default: current year).",
    )
    parser.add_argument("paths", nargs="*", help="Optional specific files to process.")
    args = parser.parse_args()

    root = repo_root()
    files = collect_files(root, staged=args.staged, explicit=args.paths)

    missing: list[Path] = []
    updated: list[Path] = []

    for rel in files:
        full = root / rel
        content = full.read_text(encoding="utf-8")
        if has_spdx_header(content):
            continue
        if args.check:
            missing.append(rel)
        else:
            full.write_text(make_header(rel, args.year) + content, encoding="utf-8")
            updated.append(rel)

    if args.check:
        if missing:
            print("Missing SPDX license header in:", file=sys.stderr)
            for rel in missing:
                print(f"  - {rel}", file=sys.stderr)
            print(
                "\nRun `./scripts/spdx-headers.py` to add the required headers.",
                file=sys.stderr,
            )
            return 1
        return 0

    for rel in updated:
        print(f"added SPDX header ({license_for(rel)}): {rel}")
    print(f"Done. Updated {len(updated)} file(s).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
