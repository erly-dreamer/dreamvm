#!/usr/bin/env bash
# e6-jitless.sh -- three-arm interleaved counter A/B for decision E6.
#
# Arms (all release, unsafe-arena collector, embedded OTP, jemalloc):
#   jit    default binary, shipped hotness threshold 8
#   deny   THE SAME binary with DREAM_JIT_HOTNESS=4294967295 (admits nothing)
#   nojit  a second binary built without the `unsafe-jit` feature at all
#
# Workloads, sizes, fixtures and boot subtraction are perf-counters.sh's
# maintained rows verbatim; only the DREAM side is measured (OTP is invariant
# across the arms, so it is not re-run here).
set -uo pipefail
set -f   # the callext_bif arg is a literal [0]; no globbing

ROOT=/home/devuser/projects/dreamvm/.claude/agent-pool/slot-2
FIX="$ROOT/crates/dreamvm-test-fixtures/fixtures"
BIN_JIT=/home/devuser/dream-slot-2-disk/e6/dreamvm-jit
BIN_NOJIT=/home/devuser/dream-slot-2-disk/e6/dreamvm-nojit
EVENTS=task-clock:u,cycles:u,instructions:u
ROUNDS="${ROUNDS:-5}"
OUT="${OUT:-/home/devuser/dream-slot-2-disk/e6/samples.tsv}"
WORKLOADS="${WORKLOADS:-boot fib mutual tailchain ring gen_server callext callext_bif sieve}"

args_for() {
    case "$1" in
    boot)        echo "$FIX/fib.beam fib:fib/1 1" ;;
    fib)         echo "$FIX/fib.beam fib:fib/1 37 --pa $FIX" ;;
    mutual)      echo "$FIX/rec_mutual.beam rec_mutual:mf/1 40 --pa $FIX" ;;
    tailchain)   echo "$FIX/jit_tailchain.beam jit_tailchain:run/1 100000000 --pa $FIX" ;;
    ring)        echo "$FIX/ring.beam ring:run/2 1000 750000 --pa $FIX" ;;
    gen_server)  echo "$FIX/ping_pong_bench.beam ping_pong_bench:run/1 300000 --pa $FIX --pa $FIX/otp" ;;
    callext)     echo "$FIX/jit_callext_a.beam jit_callext_a:run/2 100000000 0 --pa $FIX" ;;
    callext_bif) echo "$FIX/callext_bif_loop.beam callext_bif_loop:run/2 200000000 [0] --pa $FIX" ;;
    sieve)       echo "$FIX/sieve.beam sieve:run/1 16000 --pa $FIX" ;;
    *) return 1 ;;
    esac
}

bin_for()  { case "$1" in nojit) echo "$BIN_NOJIT" ;; *) echo "$BIN_JIT" ;; esac; }
hot_for()  { case "$1" in deny)  echo "4294967295" ;; *) echo "" ;; esac; }

counter() {
    awk -F, -v ev="$2" '
        $3 ~ ev && $1 ~ /^[0-9]/ { s += $1; found = 1 }
        END { if (!found) exit 1; if (s == int(s)) printf "%.0f\n", s; else printf "%.4f\n", s }' "$1"
}

tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
printf 'round\tworkload\tarm\tstart_iso\tend_iso\tinstructions\tcycles\ttask_clock_ms\tloadavg1\n' > "$OUT"

# One answer-equality pass per workload before any timing.
if [ "${SKIP_ANSWERS:-0}" != "1" ]; then
for w in $WORKLOADS; do
    ans_ref=""
    for arm in jit deny nojit; do
        # shellcheck disable=SC2046
        ans="$(DREAM_JIT_HOTNESS="$(hot_for "$arm")" "$(bin_for "$arm")" run $(args_for "$w") 2>/dev/null | tail -1)"
        if [ -z "$ans_ref" ]; then ans_ref="$ans"; echo "answer $w $arm: $ans"
        elif [ "$ans" != "$ans_ref" ]; then echo "MISMATCH $w $arm: '$ans' != '$ans_ref'"; exit 1
        else echo "answer $w $arm: $ans (match)"; fi
    done
done
fi

for ((r = 1; r <= ROUNDS; r++)); do
    for w in $WORKLOADS; do
        for arm in jit deny nojit; do
            la="$(awk '{print $1}' /proc/loadavg)"
            t_start="$(date -Is)"
            # shellcheck disable=SC2046
            DREAM_JIT_HOTNESS="$(hot_for "$arm")" \
                perf stat -x, -r 1 -e "$EVENTS" -o "$tmp/s" -- \
                "$(bin_for "$arm")" run $(args_for "$w") >/dev/null 2>&1
            i="$(counter "$tmp/s" instructions)" || i=NA
            c="$(counter "$tmp/s" cycles)" || c=NA
            t="$(counter "$tmp/s" task-clock)" || t=NA
            t_end="$(date -Is)"
            printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$r" "$w" "$arm" "$t_start" "$t_end" "$i" "$c" "$t" "$la" >> "$OUT"
            echo "r$r $w $arm $t_start..$t_end ins=$i cyc=$c task=$t la=$la"
        done
    done
done
echo "done -> $OUT"
