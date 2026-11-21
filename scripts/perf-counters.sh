#!/usr/bin/env bash
#
# perf-counters.sh -- hardware-counter REPORT rig (DREAM vs C BEAM).
#
# WHAT THIS IS
#   A counters-based companion to perf-throughput.sh's wall-clock compute
#   ratios. For each workload it runs BOTH VMs under `perf stat` and reports
#   per-counter output for instructions:u, cycles:u, and task-clock:u.
#   Instruction, cycle, and net CPU ratios subtract each VM's boot-only
#   baseline. The total_cpu row reports full-command task-clock, including
#   boot, alongside the boot-subtracted net_cpu row.
#
#   Why counters: on a busy box, instructions:u is deterministic to ~0.02%
#   while wall time swings several percent; cycles:u sits in between. The
#   three ratios TOGETHER are the report -- divergence between them is
#   diagnostic (lower instructions with worse cycles = a layout/stall
#   problem; see docs/perf/runs/process-row-negative-probes-2026-07-08.md).
#   instructions-ratio tracks WORK, not SPEED: a VM with higher IPC does
#   more instructions per cycle, so read instructions alongside cycles,
#   never alone. Verdicts stay with perf-throughput.sh; this rig REPORTS.
#
# CROSS-VM COMPARABILITY RULES (docs/perf/quiet-host-measurement.md)
#   - OTP runs pinned: `+S 1:1 +sbwt none`. Unpinned, the 32 scheduler
#     threads' busy-wait inflated OTP fib cycles 2.6x on this box.
#   - DREAM runs its default config (idle workers park; they contribute
#     ~0 to user-space counters). Override via DREAM_ARGS if needed.
#   - Boot subtraction: each VM gets a boot-only run (same flags,
#     immediate halt). Instructions, cycles, and net CPU subtract that
#     baseline. total_cpu keeps the full-command task-clock. Counters
#     subtract linearly (unlike wall under the in-band timer protocol).
#   - Keep workloads >= ~10x their VM's boot instructions or the
#     subtraction noise dominates; the rig prints the boot share so a
#     too-small row is visible instead of silently wrong.
#
# USAGE
#   scripts/perf-counters.sh                    # default workload set
#   REPEAT=7 scripts/perf-counters.sh           # more perf-stat repeats
#   DREAM_CLI_BIN=/path/dreamvm scripts/perf-counters.sh
#
# ENV OVERRIDES
#   DREAM_CLI_BIN  DREAM binary (default target/release/dreamvm)
#   REPEAT         perf stat -r count (default 5)
#   WORKLOADS      space-separated rows to run (default includes every row)
#   FIB_N / MUTUAL_N / TAILCHAIN_N / RING_N / RING_K / GENSERVER_N /
#   CALLEXT_N / CALLEXT_BIF_N
#                  workload sizes (defaults below match the focused set)
#
# EXIT STATUS
#   0 all rows ran and both VMs produced the same workload answer;
#   1 a correctness mismatch or a failed run (the row is reported, the
#     sweep continues, the exit reflects that something needs a look).

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

DREAM_CLI_BIN="${DREAM_CLI_BIN:-$ROOT/target/release/dreamvm}"
REPEAT="${REPEAT:-5}"
WORKLOADS="${WORKLOADS:-fib mutual tailchain ring gen_server callext callext_bif}"
FIXTURES="$ROOT/crates/dreamvm-test-fixtures/fixtures"

# Resolve the pinned OTP install through mise so an OTP bump does not require
# hand-editing this path (mise reads the repo's erlang pin).
MISE_OTP="$(mise where erlang 2>/dev/null)"
ERL="$MISE_OTP/bin/erl"

FIB_N="${FIB_N:-37}"
MUTUAL_N="${MUTUAL_N:-40}"
TAILCHAIN_N="${TAILCHAIN_N:-100000000}"
# ring/gen_server resized 2026-07-10: at the old sizes (RING_K=50000,
# GENSERVER_N=100000) the OTP side was boot-dominated (83% / 40% boot
# share -- the rig's own flag), so the subtracted ratio rode on a small
# net. Sized so OTP net compute clears a ~25% boot share.
RING_N="${RING_N:-1000}"
RING_K="${RING_K:-750000}"
GENSERVER_N="${GENSERVER_N:-300000}"
# The call_ext rows are intentionally larger than their wall-clock siblings.
# Hardware counters include VM boot and subtract it afterwards, so both sides
# need enough loop work to keep that subtraction away from the noise floor.
CALLEXT_N="${CALLEXT_N:-100000000}"
CALLEXT_BIF_N="${CALLEXT_BIF_N:-200000000}"

EVENTS="task-clock:u,cycles:u,instructions:u"

[[ -x "$DREAM_CLI_BIN" ]] || { echo "error: DREAM binary not found at $DREAM_CLI_BIN" >&2; exit 1; }
[[ -n "$MISE_OTP" && -x "$ERL" ]] || { echo "error: pinned mise erlang not found (mise where erlang -> '$MISE_OTP'); run 'mise install'" >&2; exit 1; }
command -v perf >/dev/null || { echo "error: perf not available" >&2; exit 1; }

for workload in $WORKLOADS; do
    case "$workload" in
        fib|mutual|tailchain|ring|gen_server|callext|callext_bif) ;;
        *) echo "error: unknown workload '$workload' in WORKLOADS" >&2; exit 1;;
    esac
done

want_row() {
    [[ " $WORKLOADS " == *" $1 "* ]]
}

# run_counters <label> <outfile> -- <cmd...>
# perf stat -x, CSV: value,unit,event,... ; extract value per event.
run_counters() {
    local out="$1"; shift
    perf stat -x, -r "$REPEAT" -e "$EVENTS" -o "$out" -- "$@" >/dev/null 2>&1
}

# counter <file> <event-prefix> -> raw value (task-clock is msec float; others int)
counter() {
    # Hybrid CPUs (separate cpu_core/cpu_atom PMUs) emit one row per PMU
    # for the same logical event; sum the numeric rows and skip
    # "<not counted>" so the total is scheduling-independent.
    awk -F, -v ev="$2" '
        $3 ~ ev && $1 ~ /^[0-9]/ { s += $1; found = 1 }
        END {
            if (!found) exit 1
            if (ev ~ /task-clock/) printf "%.6f\n", s
            else if (s == int(s)) printf "%.0f\n", s
            else printf "%.2f\n", s
        }' "$1"
}

fail=0
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# --- boot-only baselines -------------------------------------------------
# DREAM: run a trivial fixture that returns immediately.
run_counters "$tmp/dream_boot" \
    "$DREAM_CLI_BIN" run "$FIXTURES/fib.beam" fib:fib/1 1
# OTP: pinned boot + immediate halt.
run_counters "$tmp/otp_boot" \
    "$ERL" +S 1:1 +sbwt none -noshell -eval 'erlang:halt(0).'

D_BOOT_I="$(counter "$tmp/dream_boot" instructions)"
D_BOOT_C="$(counter "$tmp/dream_boot" cycles)"
D_BOOT_T="$(counter "$tmp/dream_boot" task-clock)"
C_BOOT_I="$(counter "$tmp/otp_boot" instructions)"
C_BOOT_C="$(counter "$tmp/otp_boot" cycles)"
C_BOOT_T="$(counter "$tmp/otp_boot" task-clock)"

echo "boot baselines (used for subtraction and CPU context):"
printf '  DREAM  boot: %14s ins  %14s cyc\n' "$D_BOOT_I" "$D_BOOT_C"
printf '  C BEAM boot: %14s ins  %14s cyc\n' "$C_BOOT_I" "$C_BOOT_C"
printf '  DREAM  boot: %14s ms task-clock\n' "$D_BOOT_T"
printf '  C BEAM boot: %14s ms task-clock\n' "$C_BOOT_T"
echo

printf '%-12s | %-10s | %12s | %12s | %10s | %s\n' \
    workload metric DREAM "C BEAM" ratio "boot-share D/C"
echo "-------------------------------------------------------------------------------"

# row <name> <dream-answer-cmd...> -- <otp-expr> -- <dream-run-args...>
row() {
    local name="$1"; shift
    local otp_expr="$1"; shift
    # remaining args: dream run args
    local d_out="$tmp/${name}_d" c_out="$tmp/${name}_c"

    # correctness: one plain run each, compare answers
    local d_ans c_ans
    d_ans="$("$DREAM_CLI_BIN" run "$@" 2>/dev/null | tail -1)" || d_ans="DREAM-RUN-FAILED"
    # Both VMs append the broad fixture directories so a fixture whose module
    # name matches OTP (for example `global`) cannot shadow the runtime's own
    # copy during kernel boot.
    c_ans="$("$ERL" +S 1:1 +sbwt none -noshell -pz "$FIXTURES" -pz "$FIXTURES/otp" -eval \
        "io:format(\"~p~n\", [$otp_expr]), erlang:halt(0)." 2>/dev/null | tail -1)" \
        || c_ans="OTP-RUN-FAILED"
    if [[ "$d_ans" != "$c_ans" ]]; then
        echo "$name: CORRECTNESS MISMATCH dream=$d_ans otp=$c_ans -- row skipped"
        fail=1
        return
    fi

    run_counters "$d_out" "$DREAM_CLI_BIN" run "$@" || { echo "$name: dream perf run failed"; fail=1; return; }
    run_counters "$c_out" "$ERL" +S 1:1 +sbwt none -noshell -pz "$FIXTURES" -pz "$FIXTURES/otp" -eval \
        "$otp_expr, erlang:halt(0)." || { echo "$name: otp perf run failed"; fail=1; return; }

    local d_i c_i d_c c_c d_t c_t
    d_i="$(counter "$d_out" instructions)"; c_i="$(counter "$c_out" instructions)"
    d_c="$(counter "$d_out" cycles)";       c_c="$(counter "$c_out" cycles)"
    d_t="$(counter "$d_out" task-clock)";    c_t="$(counter "$c_out" task-clock)"

    awk -v n="$name" \
        -v di="$d_i" -v ci="$c_i" -v dc="$d_c" -v cc="$c_c" -v dt="$d_t" -v ct="$c_t" \
        -v dbi="$D_BOOT_I" -v cbi="$C_BOOT_I" -v dbc="$D_BOOT_C" -v cbc="$C_BOOT_C" \
        -v dbt="$D_BOOT_T" -v cbt="$C_BOOT_T" '
    function fmt(v) { return sprintf("%.3fB", v / 1e9) }
    function fmt_seconds(v) { return sprintf("%.6fs", v / 1000) }
    function pct(b, t) { return sprintf("%.0f%%", 100 * b / t) }
    BEGIN {
        ndi = di - dbi; nci = ci - cbi; ndc = dc - dbc; ncc = cc - cbc
        ndt = dt - dbt; nct = ct - cbt
        if (nci <= 0 || ncc <= 0 || ndt <= 0 || nct <= 0) {
            printf "%-12s | workload too small vs boot -- row not comparable\n", n
            exit
        }
        flag = ""
        if (dbi / di > 0.3 || cbi / ci > 0.3 || dbt / dt > 0.3 || cbt / ct > 0.3)
            flag = "  << boot-dominated, resize"
        printf "%-12s | %-10s | %12s | %12s | %10.2f | %s / %s%s\n", \
            n, "ins", fmt(ndi), fmt(nci), ndi / nci, pct(dbi, di), pct(cbi, ci), flag
        printf "%-12s | %-10s | %12s | %12s | %10.2f |\n", \
            "", "cyc", fmt(ndc), fmt(ncc), ndc / ncc
        printf "%-12s | %-10s | %12s | %12s | %10.2f |\n", \
            "", "total_cpu", fmt_seconds(dt), fmt_seconds(ct), dt / ct
        printf "%-12s | %-10s | %12s | %12s | %10.2f | %s / %s%s\n", \
            "", "net_cpu", fmt_seconds(ndt), fmt_seconds(nct), ndt / nct, pct(dbt, dt), pct(cbt, ct), flag
    }'
}

if want_row fib; then
    row fib \
        "fib:fib($FIB_N)" \
        "$FIXTURES/fib.beam" fib:fib/1 "$FIB_N" --pz "$FIXTURES"
fi

if want_row mutual; then
    row mutual \
        "rec_mutual:mf($MUTUAL_N)" \
        "$FIXTURES/rec_mutual.beam" rec_mutual:mf/1 "$MUTUAL_N" --pz "$FIXTURES"
fi

if want_row tailchain; then
    row tailchain \
        "jit_tailchain:run($TAILCHAIN_N)" \
        "$FIXTURES/jit_tailchain.beam" jit_tailchain:run/1 "$TAILCHAIN_N" --pz "$FIXTURES"
fi

if want_row ring; then
    row ring \
        "ring:run($RING_N, $RING_K)" \
        "$FIXTURES/ring.beam" ring:run/2 "$RING_N" "$RING_K" --pz "$FIXTURES"
fi

if want_row gen_server; then
    row gen_server \
        "ping_pong_bench:run($GENSERVER_N)" \
        "$FIXTURES/ping_pong_bench.beam" ping_pong_bench:run/1 "$GENSERVER_N" \
        --pz "$FIXTURES" --pz "$FIXTURES/otp"
fi

if want_row callext; then
    row callext \
        "jit_callext_a:run($CALLEXT_N, 0)" \
        "$FIXTURES/jit_callext_a.beam" jit_callext_a:run/2 "$CALLEXT_N" 0 \
        --pz "$FIXTURES"
fi

if want_row callext_bif; then
    row callext_bif \
        "callext_bif_loop:run($CALLEXT_BIF_N, [0])" \
        "$FIXTURES/callext_bif_loop.beam" callext_bif_loop:run/2 \
        "$CALLEXT_BIF_N" "[0]" --pz "$FIXTURES"
fi

echo
echo "ins, cyc, and net_cpu ratios subtract boot; total_cpu includes boot."
echo "Lower ratios are better; compare total_cpu with net_cpu to see boot cost."
echo "Read ins WITH cyc: instruction parity at higher IPC means DREAM is faster."
echo "OTP pinned +S 1:1 +sbwt none; DREAM default config. REPEAT=$REPEAT."

exit "$fail"
