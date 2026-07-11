#!/usr/bin/env bash
# min-of-N instructions:u harness. Usage: measure.sh <N-reps> <label> -- <cmd...>
set -euo pipefail
REPS="$1"; shift
LABEL="$1"; shift
[[ "$1" == "--" ]] && shift
min=""
for i in $(seq 1 "$REPS"); do
    out="$(perf stat -x, -e instructions:u -- "$@" 2>&1 >/dev/null || true)"
    v="$(printf '%s\n' "$out" | awk -F, '$3 ~ /instructions/ {print $1; exit}')"
    [[ -z "$v" ]] && continue
    if [[ -z "$min" || "$v" -lt "$min" ]]; then min="$v"; fi
done
printf '%-28s min-of-%s ins:u = %s\n' "$LABEL" "$REPS" "$min"
