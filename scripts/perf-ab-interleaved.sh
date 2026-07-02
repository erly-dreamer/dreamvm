#!/usr/bin/env bash
# perf-ab-interleaved.sh -- the canonical quiet-box A/B runner.
#
# Runs N interleaved rounds of two-or-more labelled commands and reports
# per-label min + median wall time in milliseconds. Interleaving (A B A B ...)
# is the discipline: it spreads host noise evenly across variants instead of
# letting a load burst poison one side (the C12-C16 / instruction-shrink
# lesson -- see docs/perf/experiments/jit-net-win.md for the method's history).
#
# Usage:
#   scripts/perf-ab-interleaved.sh ROUNDS 'label=command' 'label=command' [...]
#
# Example (JIT-vs-interp on the fib fixture):
#   scripts/perf-ab-interleaved.sh 9 \
#     'interp=$HOME/dream-main-disk/release/dreamvm run fib.beam fib:fib/1 35' \
#     'jit=$HOME/dream-jit-disk/release/dreamvm run fib.beam fib:fib/1 35'
#
# Notes:
# - Commands run through `bash -c`, working directory = caller's.
# - min answers "how fast when the box was quietest"; median answers "typical".
#   Disagreement between them beyond a few percent means the box is NOT quiet
#   enough for a verdict -- rerun later rather than squinting.
# - Round-0 output of each command is echoed once so you can eyeball that both
#   variants actually computed the same thing.

set -euo pipefail

if [ "$#" -lt 3 ]; then
    echo "usage: $0 ROUNDS 'label=command' 'label=command' [...]" >&2
    exit 2
fi

rounds="$1"
shift

labels=()
cmds=()
for spec in "$@"; do
    labels+=("${spec%%=*}")
    cmds+=("${spec#*=}")
done

declare -A samples
for lbl in "${labels[@]}"; do samples[$lbl]=""; done

now_ms() { date +%s%3N; }

for ((r = 0; r < rounds; r++)); do
    for i in "${!labels[@]}"; do
        lbl="${labels[$i]}"
        cmd="${cmds[$i]}"
        t0=$(now_ms)
        out=$(bash -c "$cmd" 2>&1) || {
            echo "FAIL [$lbl] round $r: $out" >&2
            exit 1
        }
        t1=$(now_ms)
        samples[$lbl]="${samples[$lbl]} $((t1 - t0))"
        if [ "$r" -eq 0 ]; then
            echo "--- $lbl (round 0 output, for result-equality eyeball):"
            echo "$out" | head -5
        fi
    done
    echo "round $((r + 1))/$rounds done" >&2
done

echo
printf '%-20s %8s %8s   %s\n' label min median samples_ms
for lbl in "${labels[@]}"; do
    sorted=$(echo "${samples[$lbl]}" | tr ' ' '\n' | grep -v '^$' | sort -n)
    min=$(echo "$sorted" | head -1)
    med=$(echo "$sorted" | awk '{a[NR]=$1} END {print (NR%2) ? a[(NR+1)/2] : int((a[NR/2]+a[NR/2+1])/2)}')
    printf '%-20s %8s %8s   %s\n' "$lbl" "$min" "$med" "$(echo "$sorted" | tr '\n' ' ')"
done
