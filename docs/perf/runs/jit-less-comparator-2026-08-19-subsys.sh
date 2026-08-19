#!/usr/bin/env bash
# e6b-subsys.sh -- JIT-less comparator for the maintained SUBSYSTEM rows.
#
# Extends the decision-E6 method (docs/perf/runs/jit-less-interval-2026-08-19.md)
# from the seven CPU rows to `scripts/perf-subsystems.sh`'s maintained rows.
#
# Arms (all release, `unsafe-arena` collector, embedded OTP, jemalloc):
#   jit    default binary, shipped hotness threshold 8
#   deny   THE SAME binary with DREAM_JIT_HOTNESS=4294967295 (admits nothing)
#   nojit  a second binary built without the `unsafe-jit` feature at all
#   otp    the mise-pinned C BEAM, `+sbwt none`, same eval string
#
# Row expressions, sizes, fixtures, staged ebin and per-(arm, +S) boot
# subtraction are perf-subsystems.sh's verbatim, so every row here is
# comparable to a row on the performance status page.
set -uo pipefail

ROOT=/home/devuser/projects/dreamvm/.claude/agent-pool/slot-2
FIX="$ROOT/crates/dreamvm-test-fixtures/fixtures"
BIN_JIT=/home/devuser/dream-slot-2-disk/e6b/dreamvm-jit
BIN_NOJIT=/home/devuser/dream-slot-2-disk/e6b/dreamvm-nojit
MISE_OTP="$(mise where erlang 2>/dev/null)"
ERL="$MISE_OTP/bin/erl"
EVENTS=task-clock:u,cycles:u,instructions:u
ROUNDS="${ROUNDS:-3}"
ARMS="${ARMS:-jit deny nojit otp}"
OUT="${OUT:-/home/devuser/dream-slot-2-disk/e6b/subsys-samples.tsv}"
WORK="${WORK:-/home/devuser/dream-slot-2-disk/e6b/subsys-work}"
SAMPLE_TIMEOUT="${SAMPLE_TIMEOUT:-2400}"
ROWS="${ROWS:-socket_recv_binary socket_recv_list tls_record binary_parse zlib_codec etf_roundtrip timer_churn counters_add_s1 counters_add_s4}"

# perf-subsystems.sh row sizes, verbatim.
SOCK_PKTSIZE=1200000; SOCK_COUNT=50
TLS_PKTSIZE=786432;   TLS_COUNT=40
BINPARSE_BYTES=1048576; BINPARSE_ITERS=200
ZLIB_BYTES=262144; ZLIB_CHUNK=16384; ZLIB_ITERS=80
ETF_ITERS=500
TIMER_N=200000
COUNTER_WORKERS=4; COUNTER_PER=3000000

[[ -x "$BIN_JIT" ]]   || { echo "missing $BIN_JIT" >&2; exit 1; }
[[ -x "$BIN_NOJIT" ]] || { echo "missing $BIN_NOJIT" >&2; exit 1; }
[[ -x "$ERL" ]]       || { echo "missing pinned erl ($ERL)" >&2; exit 1; }

rm -rf "$WORK"; mkdir -p "$WORK/ebin"
# Stage ONLY subsys_*.beam: the flat fixture dir holds kernel-colliding stubs.
cp "$FIX"/subsys_*.beam "$WORK/ebin/"
CERT="$WORK/cert.pem"; KEY="$WORK/key.pem"
openssl req -x509 -newkey rsa:2048 -keyout "$KEY" -out "$CERT" -days 2 -nodes \
    -subj "/CN=localhost" >/dev/null 2>&1 || { echo "openssl failed" >&2; exit 1; }

sched_for() { case "$1" in counters_add_s4) echo 4 ;; *) echo 1 ;; esac; }

expr_for() {
    case "$1" in
    boot_s1|boot_s4)      echo 'halt(0).' ;;
    socket_recv_binary)   echo "io:format(\"~p~n\", [subsys_socket:run(passive, binary, 4, $SOCK_PKTSIZE, $SOCK_COUNT)]), halt(0)." ;;
    socket_recv_list)     echo "io:format(\"~p~n\", [subsys_socket:run(passive, list, 4, $SOCK_PKTSIZE, $SOCK_COUNT)]), halt(0)." ;;
    tls_record)           echo "io:format(\"~p~n\", [subsys_tls:run(passive, \"$CERT\", \"$KEY\", $TLS_PKTSIZE, $TLS_COUNT)]), halt(0)." ;;
    binary_parse)         echo "io:format(\"~p~n\", [subsys_binparse:run($BINPARSE_BYTES, $BINPARSE_ITERS)]), halt(0)." ;;
    zlib_codec)           echo "io:format(\"~p~n\", [subsys_zlib:run($ZLIB_BYTES, $ZLIB_CHUNK, $ZLIB_ITERS)]), halt(0)." ;;
    etf_roundtrip)        echo "io:format(\"~p~n\", [subsys_etf:run($ETF_ITERS)]), halt(0)." ;;
    timer_churn)          echo "io:format(\"~p~n\", [subsys_timers:run($TIMER_N)]), halt(0)." ;;
    counters_add_s1|counters_add_s4) echo "io:format(\"~p~n\", [subsys_counters:run($COUNTER_WORKERS, $COUNTER_PER)]), halt(0)." ;;
    *) return 1 ;;
    esac
}

# run_row <arm> <row> -> echoes the command as an array via global CMD
build_cmd() { # <arm> <row>
    local arm="$1" row="$2" s e
    s="$(sched_for "$row")"
    case "$row" in boot_s1) s=1 ;; boot_s4) s=4 ;; esac
    e="$(expr_for "$row")"
    case "$arm" in
    otp)   CMD=("$ERL" +S "$s" +sbwt none -noshell -pz "$WORK/ebin" -eval "$e") ;;
    nojit) CMD=("$BIN_NOJIT" erl +S "$s" -noshell -pz "$WORK/ebin" -eval "$e") ;;
    *)     CMD=("$BIN_JIT"   erl +S "$s" -noshell -pz "$WORK/ebin" -eval "$e") ;;
    esac
}

hot_for() { case "$1" in deny) echo "4294967295" ;; *) echo "" ;; esac; }

counter() {
    awk -F, -v ev="$2" '
        $3 ~ ev && $1 ~ /^[0-9]/ { s += $1; found = 1 }
        END { if (!found) exit 1; if (s == int(s)) printf "%.0f\n", s; else printf "%.4f\n", s }' "$1"
}

tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
printf 'round\trow\tarm\tschedulers\tstart_iso\tend_iso\tinstructions\tcycles\ttask_clock_ms\tloadavg1\n' > "$OUT"

# One answer-equality pass per row across every arm, before any timing.
if [ "${SKIP_ANSWERS:-0}" != "1" ]; then
for row in $ROWS; do
    ref=""
    for arm in $ARMS; do
        build_cmd "$arm" "$row"
        ans="$(DREAM_JIT_HOTNESS="$(hot_for "$arm")" timeout "$SAMPLE_TIMEOUT" "${CMD[@]}" 2>/dev/null | tail -1)"
        if [ -z "$ref" ]; then ref="$ans"; echo "answer $row $arm: $ans"
        elif [ "$ans" != "$ref" ]; then echo "MISMATCH $row $arm: '$ans' != '$ref'"; exit 1
        else echo "answer $row $arm: $ans (match)"; fi
    done
done
fi

for ((r = 1; r <= ROUNDS; r++)); do
    for row in boot_s1 boot_s4 $ROWS; do
        for arm in $ARMS; do
            build_cmd "$arm" "$row"
            la="$(awk '{print $1}' /proc/loadavg)"
            t_start="$(date -Is)"
            DREAM_JIT_HOTNESS="$(hot_for "$arm")" \
                perf stat -x, -r 1 -e "$EVENTS" -o "$tmp/s" -- \
                timeout "$SAMPLE_TIMEOUT" "${CMD[@]}" >/dev/null 2>&1
            i="$(counter "$tmp/s" instructions)" || i=NA
            c="$(counter "$tmp/s" cycles)" || c=NA
            t="$(counter "$tmp/s" task-clock)" || t=NA
            t_end="$(date -Is)"
            s="$(sched_for "$row")"; case "$row" in boot_s1) s=1 ;; boot_s4) s=4 ;; esac
            printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
                "$r" "$row" "$arm" "$s" "$t_start" "$t_end" "$i" "$c" "$t" "$la" >> "$OUT"
            echo "r$r $row $arm +S$s $t_start..$t_end ins=$i cyc=$c task=$t la=$la"
        done
    done
done
echo "done -> $OUT"
