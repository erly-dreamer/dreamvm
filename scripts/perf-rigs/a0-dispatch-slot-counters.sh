#!/usr/bin/env bash
#
# a0-dispatch-slot-counters.sh -- Gate-2 A0 interleaved counter A/B:
# slot vs baked native cross-module dispatch (one JIT binary, switched by
# DREAM_JIT_EXT_DISPATCH), plus an interpreter-caller leg from a no-JIT
# build. The workload is the committed A0 checkpoint fixture chain
# (jit_slot_drv -> jit_slot_caller -> jit_slot_callee; every boundary a
# real own-frame cross-module call).
#
# DISCIPLINE (docs/perf/quiet-host-measurement.md): instructions:u is the
# verdict signal (hybrid PMU rows summed by the consumer; deterministic to
# ~0.1% under load); cycles/task-clock are color; both sides pinned to one
# core class (taskset -c 0-7 = P-cores on this box); reps interleaved
# slot/baked/interp so drift hits every leg. Results belong in a dated
# docs/perf/runs/ record (first: a0-dispatch-slot-2026-07-17.md), never in
# this file.
#
# USAGE
#   cargo build --release -p dreamvm-cli && cp target/release/dreamvm /tmp/dreamvm-jit
#   cargo build --release -p dreamvm-cli --no-default-features \
#     --features unsafe-arena,embedded-otp,embedded-elixir && \
#     cp target/release/dreamvm /tmp/dreamvm-nojit
#   BIN=/tmp/dreamvm-jit NOJIT_BIN=/tmp/dreamvm-nojit OUT=/tmp/a0-counters \
#     bash scripts/perf-rigs/a0-dispatch-slot-counters.sh
#
# ENV
#   BIN        JIT-enabled release dreamvm (required)
#   NOJIT_BIN  no-JIT release dreamvm (optional; skips the interp leg if unset)
#   N          driver iterations (default 5000000; 4 boundary calls each)
#   REPS       interleaved reps per config (default 7)
#   OUT        output directory for raw perf CSVs (default ./a0-counters)
#   CPUS       taskset CPU list (default 0-7)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
FIX="$ROOT/crates/dreamvm-test-fixtures/fixtures"
BIN="${BIN:?set BIN to the JIT-enabled release dreamvm}"
NOJIT_BIN="${NOJIT_BIN:-}"
N="${N:-5000000}"
REPS="${REPS:-7}"
OUT="${OUT:-./a0-counters}"
CPUS="${CPUS:-0-7}"
mkdir -p "$OUT"

EVENTS=instructions:u,cycles:u,task-clock:u

run_one() { # cfg rep
    local cfg="$1" rep="$2" b="$BIN" envs=()
    case "$cfg" in
        slot)   envs=(DREAM_JIT_EXT_DISPATCH=slot) ;;
        baked)  envs=(DREAM_JIT_EXT_DISPATCH=baked) ;;
        interp) b="$NOJIT_BIN" ;;
    esac
    taskset -c "$CPUS" perf stat -x, -e "$EVENTS" -o "$OUT/${cfg}_${rep}.csv" -- \
        env "${envs[@]}" "$b" run "$FIX/jit_slot_drv.beam" 'jit_slot_drv:run/1' "$N" --pa "$FIX" \
        > "$OUT/${cfg}_${rep}.ans" 2>/dev/null
}

boot_one() { # tag binary -- boot-only baseline to subtract per binary
    taskset -c "$CPUS" perf stat -x, -e "$EVENTS" -r 3 -o "$OUT/boot_$1.csv" -- \
        "$2" run "$FIX/fib.beam" fib:fib/1 1 >/dev/null 2>&1
}

echo "== correctness gate (all configs must agree; oracle: pinned OTP) =="
env DREAM_JIT_EXT_DISPATCH=slot "$BIN" run "$FIX/jit_slot_drv.beam" 'jit_slot_drv:run/1' "$N" --pa "$FIX" | tail -1 > "$OUT/ans_slot"
env DREAM_JIT_EXT_DISPATCH=baked "$BIN" run "$FIX/jit_slot_drv.beam" 'jit_slot_drv:run/1' "$N" --pa "$FIX" | tail -1 > "$OUT/ans_baked"
if [[ -n "$NOJIT_BIN" ]]; then
    "$NOJIT_BIN" run "$FIX/jit_slot_drv.beam" 'jit_slot_drv:run/1' "$N" --pa "$FIX" | tail -1 > "$OUT/ans_interp"
fi
if command -v mise >/dev/null 2>&1; then
    mise exec -- erl +S 1:1 +sbwt none -noshell -pz "$FIX" -eval \
        "io:format(\"~p~n\",[jit_slot_drv:run($N)]), halt()." 2>/dev/null | tail -1 > "$OUT/ans_otp" || true
fi
sort -u "$OUT"/ans_*
[[ "$(sort -u "$OUT"/ans_* | wc -l)" == 1 ]] || { echo "CORRECTNESS MISMATCH"; exit 1; }

boot_one jit "$BIN"
[[ -n "$NOJIT_BIN" ]] && boot_one nojit "$NOJIT_BIN"

echo "== interleaved reps (slot/baked${NOJIT_BIN:+/interp}) =="
for rep in $(seq 1 "$REPS"); do
    run_one slot "$rep"
    run_one baked "$rep"
    [[ -n "$NOJIT_BIN" ]] && run_one interp "$rep"
    echo "rep $rep done"
done

echo "raw perf CSVs in $OUT -- sum the hybrid-PMU rows per event, subtract"
echo "the matching boot_*.csv baseline, and take medians per config."
