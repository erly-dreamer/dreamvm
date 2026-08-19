#!/usr/bin/env bash
#
# perf-daemon.sh -- multi-scheduler (+S N) hardware-counter REPORT rig
# (DREAM vs C BEAM), the daemon-shaped companion to perf-counters.sh.
#
# WHY THIS EXISTS
#   `dream run` is hardwired N=1, so every single-process rig measures the
#   single-scheduler fast path -- the R2 fast-resume seam's production
#   payoff (same-process resume + switch-to-receiver firing under a real
#   multi-scheduler config with service timers, unblocked by the R2c
#   deadline-aware gate) is invisible there. This rig drives BOTH VMs
#   through their `erl -noshell -eval` front door at matched `+S N`:
#   DREAM's `erl` subcommand boots the non-distributed daemon substrate
#   (real scheduler pool, the config users actually run), and OTP's `erl`
#   is its obvious mirror. Same eval string both sides.
#
# MEASUREMENT RULES (docs/perf/ideal/README.md)
#   - Boot baselines are per (VM, +S level): boot cost scales with N, so
#     each row subtracts the baseline for ITS scheduler count.
#   - OTP runs `+sbwt none` (busy-wait off) at every N -- unpinned
#     busy-wait inflated OTP cycles 2.6x on this box. DREAM idle workers
#     park and contribute ~0 to user-space counters.
#   - instructions:u is the deterministic signal (~0.02% under load);
#     read it WITH cycles, never alone. REPORT rig: verdicts stay with
#     perf-throughput.sh / focused A/Bs.
#   - Correctness gate per row: both VMs must print the same answer.
#
# USAGE
#   scripts/perf-daemon.sh                      # default rows, S in {1,2,4}
#   S_LEVELS="1 4 8" scripts/perf-daemon.sh
#   REPEAT=7 DREAM_CLI_BIN=/path/dreamvm scripts/perf-daemon.sh
#
# EXIT STATUS
#   0 all rows ran with matching answers; 1 a mismatch or failed run
#   (the row is reported, the sweep continues).

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

DREAM_CLI_BIN="${DREAM_CLI_BIN:-$ROOT/target/release/dreamvm}"
REPEAT="${REPEAT:-5}"
FIXTURES="$ROOT/crates/dreamvm-test-fixtures/fixtures"
S_LEVELS="${S_LEVELS:-1 2 4}"

# Defaults sized so no row trips the boot-share flag behind the `erl`
# front door (~0.73-0.86B boot ins per VM): the first-baseline run at
# 100000/33 flagged every row (C-side pingpong 37%, fib 50%/56%).
PINGPONG_N="${PINGPONG_N:-400000}"
FIB_N="${FIB_N:-36}"

# Resolve the pinned OTP install through mise so an OTP bump does not require
# hand-editing this path (mise reads the repo's erlang pin). The hardcoded
# 29.0.1 path this replaces stayed on disk after the 29.0.5 bump, so the rig
# kept running and kept reporting a stale-provenance number.
MISE_OTP="$(mise where erlang 2>/dev/null)"
ERL="$MISE_OTP/bin/erl"

EVENTS="task-clock:u,cycles:u,instructions:u"

[[ -x "$DREAM_CLI_BIN" ]] || { echo "error: DREAM binary not found at $DREAM_CLI_BIN" >&2; exit 1; }
[[ -n "$MISE_OTP" && -x "$ERL" ]] || { echo "error: pinned mise erlang not found (mise where erlang -> '$MISE_OTP'); run 'mise install'" >&2; exit 1; }
command -v perf >/dev/null || { echo "error: perf not available" >&2; exit 1; }

run_counters() {
    local out="$1"; shift
    perf stat -x, -r "$REPEAT" -e "$EVENTS" -o "$out" -- "$@" >/dev/null 2>&1
}

counter() {
    # Hybrid CPUs (separate cpu_core/cpu_atom PMUs) emit one row per PMU
    # for the same logical event; sum the numeric rows and skip
    # "<not counted>" so the total is scheduling-independent.
    awk -F, -v ev="$2" '
        $3 ~ ev && $1 ~ /^[0-9]/ { s += $1; found = 1 }
        END {
            if (!found) exit 1
            if (s == int(s)) printf "%.0f\n", s
            else printf "%.2f\n", s
        }' "$1"
}

dream_eval() { # <s> <expr>
    "$DREAM_CLI_BIN" erl +S "$1" -noshell -pa "$BENCH_EBIN" \
        -eval "$2"
}

otp_eval() { # <s> <expr>
    "$ERL" +S "$1" +sbwt none -noshell -pa "$BENCH_EBIN" \
        -eval "$2"
}

fail=0
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# Stage only the declared benchmark modules. The flat fixture directory also
# contains kernel-colliding probes such as global.beam; putting that directory
# first on either VM's code path prevents the kernel global_name_server from
# starting and turns every row into a boot failure.
BENCH_EBIN="$tmp/ebin"
mkdir -p "$BENCH_EBIN"
for fixture in fib ping_pong_bench g1_counter; do
    source_beam="$FIXTURES/$fixture.beam"
    [[ -f "$source_beam" ]] || {
        echo "error: required benchmark fixture missing: $source_beam" >&2
        exit 1
    }
    cp "$source_beam" "$BENCH_EBIN/"
done

# --- per-S boot baselines --------------------------------------------------
declare -A DBI DBC CBI CBC
echo "boot baselines per +S level (subtracted from same-S rows):"
for s in $S_LEVELS; do
    run_counters "$tmp/dboot_$s" \
        "$DREAM_CLI_BIN" erl +S "$s" -noshell -eval 'erlang:halt(0).'
    run_counters "$tmp/cboot_$s" \
        "$ERL" +S "$s" +sbwt none -noshell -eval 'erlang:halt(0).'
    DBI[$s]="$(counter "$tmp/dboot_$s" instructions)"
    DBC[$s]="$(counter "$tmp/dboot_$s" cycles)"
    CBI[$s]="$(counter "$tmp/cboot_$s" instructions)"
    CBC[$s]="$(counter "$tmp/cboot_$s" cycles)"
    printf '  +S%-2s DREAM %14s ins %14s cyc | C BEAM %14s ins %14s cyc\n' \
        "$s" "${DBI[$s]}" "${DBC[$s]}" "${CBI[$s]}" "${CBC[$s]}"
done
echo

printf '%-18s | %-6s | %12s | %12s | %10s | %s\n' \
    "workload @ +S" metric DREAM "C BEAM" ratio "boot-share D/C"
echo "--------------------------------------------------------------------------------------"

# row <name> <s> <expr-that-prints-answer-and-halts>
row() {
    local name="$1" s="$2" expr="$3"
    local d_out="$tmp/${name}_S${s}_d" c_out="$tmp/${name}_S${s}_c"

    local d_ans c_ans
    d_ans="$(dream_eval "$s" "$expr" 2>/dev/null | tail -1)" || d_ans="DREAM-RUN-FAILED"
    c_ans="$(otp_eval "$s" "$expr" 2>/dev/null | tail -1)" || c_ans="OTP-RUN-FAILED"
    if [[ "$d_ans" != "$c_ans" ]]; then
        echo "$name @ +S$s: CORRECTNESS MISMATCH dream=$d_ans otp=$c_ans -- row skipped"
        fail=1
        return
    fi

    run_counters "$d_out" "$DREAM_CLI_BIN" erl +S "$s" -noshell \
        -pa "$BENCH_EBIN" -eval "$expr" \
        || { echo "$name @ +S$s: dream perf run failed"; fail=1; return; }
    run_counters "$c_out" "$ERL" +S "$s" +sbwt none -noshell \
        -pa "$BENCH_EBIN" -eval "$expr" \
        || { echo "$name @ +S$s: otp perf run failed"; fail=1; return; }

    local d_i c_i d_c c_c
    d_i="$(counter "$d_out" instructions)"; c_i="$(counter "$c_out" instructions)"
    d_c="$(counter "$d_out" cycles)";       c_c="$(counter "$c_out" cycles)"

    awk -v n="$name @ +S$s" \
        -v di="$d_i" -v ci="$c_i" -v dc="$d_c" -v cc="$c_c" \
        -v dbi="${DBI[$s]}" -v cbi="${CBI[$s]}" -v dbc="${DBC[$s]}" -v cbc="${CBC[$s]}" '
    function fmt(v) { return sprintf("%.3fB", v / 1e9) }
    function pct(b, t) { return sprintf("%.0f%%", 100 * b / t) }
    BEGIN {
        ndi = di - dbi; nci = ci - cbi; ndc = dc - dbc; ncc = cc - cbc
        if (nci <= 0 || ncc <= 0) {
            printf "%-18s | workload too small vs boot -- row not comparable\n", n
            exit
        }
        flag = ""
        if (dbi / di > 0.3 || cbi / ci > 0.3)
            flag = "  << boot-dominated, resize"
        printf "%-18s | %-6s | %12s | %12s | %10.2f | %s / %s%s\n", \
            n, "ins", fmt(ndi), fmt(nci), ndi / nci, pct(dbi, di), pct(cbi, ci), flag
        printf "%-18s | %-6s | %12s | %12s | %10.2f |\n", \
            "", "cyc", fmt(ndc), fmt(ncc), ndc / ncc
    }'
}

# The eval strings print one comparable answer, then halt.
PINGPONG_EXPR="R = ping_pong_bench:run($PINGPONG_N), io:format(\"~p~n\", [R]), erlang:halt(0)."
FIB_EXPR="R = fib:fib($FIB_N), io:format(\"~p~n\", [R]), erlang:halt(0)."
# The mixed row is the R2a shape: a hot compute process CO-RESIDENT with a
# ping-pong pair, both run to completion (deterministic answer either way).
MIXED_EXPR="{P, M} = spawn_monitor(fun() -> fib:fib($FIB_N) end), \
R = ping_pong_bench:run($PINGPONG_N), \
receive {'DOWN', M, process, P, normal} -> ok end, \
io:format(\"~p~n\", [R]), erlang:halt(0)."

for s in $S_LEVELS; do
    row pingpong "$s" "$PINGPONG_EXPR"
done
for s in $S_LEVELS; do
    row fib "$s" "$FIB_EXPR"
done
for s in $S_LEVELS; do
    row mixed "$s" "$MIXED_EXPR"
done

echo
echo "ratio = (DREAM - DREAM_boot@S) / (CBEAM - CBEAM_boot@S), lower is better."
echo "Read ins WITH cyc; the pingpong and mixed rows are the R2 seam gauges"
echo "(same-process resume + switch-to-receiver under a real scheduler pool)."
echo "OTP +sbwt none at every S; DREAM default parking. REPEAT=$REPEAT."

exit "$fail"
