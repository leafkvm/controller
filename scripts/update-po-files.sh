#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
UI_DIR="crates/leafkvm-gui/ui"
POT="crates/leafkvm-gui/lang/leafkvm-gui.pot"

# Collect .slint files transitively imported from app-window.slint.
declare -A seen=()
queue=("$UI_DIR/app-window.slint")
files=()
while [ ${#queue[@]} -gt 0 ]; do
    f="${queue[0]}"
    queue=("${queue[@]:1}")
    [ -f "$f" ] && [ -z "${seen[$f]+x}" ] || continue
    seen["$f"]=1
    files+=("$f")
    while IFS= read -r imp; do
        queue+=("$(dirname "$f")/$imp")
    done < <(grep -oE 'from[[:space:]]+"[^"]+\.slint"' "$f" | sed -E 's/.*"([^"]+)"/\1/' || true)
done
IFS=$'\n' files=($(printf '%s\n' "${files[@]}" | sort)); unset IFS

if [ "${1:-}" = "--check" ]; then
    tmp="$(mktemp)"
    trap 'rm -f "$tmp"' EXIT
    slint-tr-extractor --package-name leafkvm-gui -o "$tmp" "${files[@]}"
    diff -u <(grep -v '^"POT-Creation-Date:' "$POT") <(grep -v '^"POT-Creation-Date:' "$tmp") >/dev/null || {
        echo "error: $POT is out of date. Run: scripts/update-po-files.sh" >&2
        exit 1
    }
else
    slint-tr-extractor --package-name leafkvm-gui -o "$POT" "${files[@]}"
fi
