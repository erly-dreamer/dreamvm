#!/usr/bin/env bash
# The OTP side of the same rows, so the E6 table can be restated in the perf
# status page's DREAM/OTP ratio units. perf-counters.sh's OTP invocation and
# boot subtraction verbatim.
set -uo pipefail
ROOT=/home/devuser/projects/dreamvm/.claude/agent-pool/slot-2
FIX="$ROOT/crates/dreamvm-test-fixtures/fixtures"
ERL="$(mise where erlang)/bin/erl"
EVENTS=task-clock:u,cycles:u,instructions:u
ROUNDS="${ROUNDS:-3}"
OUT="${OUT:-/home/devuser/dream-slot-2-disk/e6/otp-samples.tsv}"

expr_for() {
    case "$1" in
    boot)        echo "ok" ;;
    fib)         echo "fib:fib(37)" ;;
    mutual)      echo "rec_mutual:mf(40)" ;;
    tailchain)   echo "jit_tailchain:run(100000000)" ;;
    ring)        echo "ring:run(1000, 750000)" ;;
    gen_server)  echo "ping_pong_bench:run(300000)" ;;
    callext)     echo "jit_callext_a:run(100000000, 0)" ;;
    callext_bif) echo "callext_bif_loop:run(200000000, [0])" ;;
    esac
}
counter() {
    awk -F, -v ev="$2" '
        $3 ~ ev && $1 ~ /^[0-9]/ { s += $1; found = 1 }
        END { if (!found) exit 1; if (s == int(s)) printf "%.0f\n", s; else printf "%.4f\n", s }' "$1"
}
tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
printf 'round\tworkload\tinstructions\tcycles\ttask_clock_ms\tloadavg1\n' > "$OUT"
for ((r = 1; r <= ROUNDS; r++)); do
    for w in boot fib mutual tailchain ring gen_server callext callext_bif; do
        la="$(awk '{print $1}' /proc/loadavg)"
        perf stat -x, -r 1 -e "$EVENTS" -o "$tmp/s" -- \
            "$ERL" +S 1:1 +sbwt none -noshell -pz "$FIX" -pz "$FIX/otp" \
            -eval "$(expr_for "$w"), erlang:halt(0)." >/dev/null 2>&1
        i="$(counter "$tmp/s" instructions)" || i=NA
        c="$(counter "$tmp/s" cycles)" || c=NA
        t="$(counter "$tmp/s" task-clock)" || t=NA
        printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$r" "$w" "$i" "$c" "$t" "$la" >> "$OUT"
        echo "r$r $w ins=$i cyc=$c task=$t la=$la"
    done
done
echo "done -> $OUT"
