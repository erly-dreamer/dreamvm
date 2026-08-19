#!/usr/bin/env bash
# e6b-daemon.sh -- JIT-less comparator for the maintained DAEMON rows.
#
# Same three-arm method as docs/perf/runs/jit-less-interval-2026-08-19.md,
# applied to `scripts/perf-daemon.sh`'s maintained rows: both VMs are driven
# through their `erl -noshell -eval` front door at matched `+S N`, so DREAM
# boots its real scheduler pool rather than the hardwired N=1 `run` path.
#
# Workload sizes, fixtures, staged ebin and per-(arm, +S) boot subtraction are
# perf-daemon.sh's verbatim.
set -uo pipefail

ROOT=/home/devuser/projects/dreamvm/.claude/agent-pool/slot-2
FIX="$ROOT/crates/dreamvm-test-fixtures/fixtures"
BIN_JIT=/home/devuser/dream-slot-2-disk/e6b/dreamvm-jit
BIN_NOJIT=/home/devuser/dream-slot-2-disk/e6b/dreamvm-nojit
# perf-daemon.sh still hardcodes the retired 29.0.1 install; resolve the pin.
MISE_OTP="$(mise where erlang 2>/dev/null)"
ERL="$MISE_OTP/bin/erl"
EVENTS=task-clock:u,cycles:u,instructions:u
ROUNDS="${ROUNDS:-3}"
ARMS="${ARMS:-jit deny nojit otp}"
S_LEVELS="${S_LEVELS:-1 2 4}"
OUT="${OUT:-/home/devuser/dream-slot-2-disk/e6b/daemon-samples.tsv}"
WORK="${WORK:-/home/devuser/dream-slot-2-disk/e6b/daemon-work}"
SAMPLE_TIMEOUT="${SAMPLE_TIMEOUT:-2400}"
ROWS="${ROWS:-pingpong fib mixed}"

PINGPONG_N="${PINGPONG_N:-400000}"
FIB_N="${FIB_N:-36}"

[[ -x "$BIN_JIT" ]]   || { echo "missing $BIN_JIT" >&2; exit 1; }
[[ -x "$BIN_NOJIT" ]] || { echo "missing $BIN_NOJIT" >&2; exit 1; }
[[ -x "$ERL" ]]       || { echo "missing pinned erl ($ERL)" >&2; exit 1; }

rm -rf "$WORK"; mkdir -p "$WORK/ebin"
for f in fib ping_pong_bench g1_counter; do cp "$FIX/$f.beam" "$WORK/ebin/"; done

expr_for() {
    case "$1" in
    boot)     echo 'erlang:halt(0).' ;;
    pingpong) echo "R = ping_pong_bench:run($PINGPONG_N), io:format(\"~p~n\", [R]), erlang:halt(0)." ;;
    fib)      echo "R = fib:fib($FIB_N), io:format(\"~p~n\", [R]), erlang:halt(0)." ;;
    mixed)    echo "{P, M} = spawn_monitor(fun() -> fib:fib($FIB_N) end), R = ping_pong_bench:run($PINGPONG_N), receive {'DOWN', M, process, P, normal} -> ok end, io:format(\"~p~n\", [R]), erlang:halt(0)." ;;
    *) return 1 ;;
    esac
}

build_cmd() { # <arm> <row> <s>
    local arm="$1" e; e="$(expr_for "$2")"
    case "$arm" in
    otp)   CMD=("$ERL" +S "$3" +sbwt none -noshell -pa "$WORK/ebin" -eval "$e") ;;
    nojit) CMD=("$BIN_NOJIT" erl +S "$3" -noshell -pa "$WORK/ebin" -eval "$e") ;;
    *)     CMD=("$BIN_JIT"   erl +S "$3" -noshell -pa "$WORK/ebin" -eval "$e") ;;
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

if [ "${SKIP_ANSWERS:-0}" != "1" ]; then
for row in $ROWS; do
    ref=""
    for arm in $ARMS; do
        build_cmd "$arm" "$row" 1
        ans="$(DREAM_JIT_HOTNESS="$(hot_for "$arm")" timeout "$SAMPLE_TIMEOUT" "${CMD[@]}" 2>/dev/null | tail -1)"
        if [ -z "$ref" ]; then ref="$ans"; echo "answer $row $arm: $ans"
        elif [ "$ans" != "$ref" ]; then echo "MISMATCH $row $arm: '$ans' != '$ref'"; exit 1
        else echo "answer $row $arm: $ans (match)"; fi
    done
done
fi

for ((r = 1; r <= ROUNDS; r++)); do
    for s in $S_LEVELS; do
        for row in boot $ROWS; do
            for arm in $ARMS; do
                build_cmd "$arm" "$row" "$s"
                la="$(awk '{print $1}' /proc/loadavg)"
                t_start="$(date -Is)"
                DREAM_JIT_HOTNESS="$(hot_for "$arm")" \
                    perf stat -x, -r 1 -e "$EVENTS" -o "$tmp/s" -- \
                    timeout "$SAMPLE_TIMEOUT" "${CMD[@]}" >/dev/null 2>&1
                i="$(counter "$tmp/s" instructions)" || i=NA
                c="$(counter "$tmp/s" cycles)" || c=NA
                t="$(counter "$tmp/s" task-clock)" || t=NA
                t_end="$(date -Is)"
                printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
                    "$r" "$row" "$arm" "$s" "$t_start" "$t_end" "$i" "$c" "$t" "$la" >> "$OUT"
                echo "r$r $row $arm +S$s $t_start..$t_end ins=$i cyc=$c task=$t la=$la"
            done
        done
    done
done
echo "done -> $OUT"
