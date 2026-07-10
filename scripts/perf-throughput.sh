#!/usr/bin/env bash
#
# perf-throughput.sh -- DREAM-vs-C-BEAM wall-clock oracle.
#
# WHAT THIS IS
#   The throughput-comparison harness named in
#   `docs/stewardship/performance-bar.md`. It runs identical Erlang
#   workloads on BOTH DREAM (the `dream run` headless path) and the
#   mise-pinned C BEAM `erl` (OTP 29.0.1), measures wall-clock time per
#   workload, and prints the ratio (DREAM / C-BEAM) so the v0.6 perf bar
#   -- "no workload more than 1.5x slower than C BEAM" -- can be
#   ADJUDICATED rather than asserted.
#
#   This is a manual measurement tool (sibling to the per-crate criterion
#   benches). It is deliberately NOT part of `just preflight` / CI: it
#   spawns a release build + an external OTP toolchain and takes tens of
#   seconds. Run it in a release-readiness walk, or whenever the perf-bar
#   question ("is DREAM within 1.5x C BEAM?") needs a fresh answer.
#
# METHODOLOGY (honesty matters -- see performance-bar.md "Honesty")
#   * SAME INPUT: both VMs load the SAME committed `.beam` fixture from
#     `crates/dreamvm-test-fixtures/fixtures/` and call the SAME MFA with
#     the SAME arguments. No per-VM tuning, no input special-casing.
#   * BUILD MODE: DREAM is a RELEASE build (`cargo build --release -p
#     dreamvm-cli`); `erl` is the mise-pinned OTP 29.0.1 default build.
#     Both are optimized, matching the criterion-style noise discipline.
#   * WALL-CLOCK: full process wall time (fork -> exit), captured with
#     `date +%s%N` (nanoseconds) around each invocation.
#
#   * THE STARTUP-FLOOR PROBLEM (this is the crux -- read it).
#     A from-process wall-clock includes VM start-up. DREAM's `dream run`
#     boots in ~4ms; C BEAM's `erl` boots the whole OTP runtime in ~120ms.
#     If we compared raw wall-clock, a workload whose actual compute is a
#     few ms would show C BEAM "losing" purely because its boot is slower
#     -- which says nothing about THROUGHPUT, the thing the perf bar is
#     about. So the harness measures each VM's start-up FLOOR once (a
#     trivial run) and reports STARTUP-SUBTRACTED COMPUTE time. THE BAR
#     VERDICT IS ON THE COMPUTE RATIO, not the raw wall-clock ratio. Raw
#     wall-clock is shown too (it is the honest "cold operator run" number)
#     but it is explicitly NOT the bar.
#   * TIMING ASYMMETRY (erl in-process, DREAM wall-minus-floor).
#     C BEAM is fast enough that for the lighter workloads its compute
#     lands BELOW the ~few-ms measurement noise of a from-process timer
#     (OTP boot dominates). For those rows, wall-clock minus floor yields
#     near-zero or noise, making the ratio a LOWER BOUND -- the "[C-floor]"
#     caveat of the original harness.
#
#     Fix: erl workload runners now bracket ONLY the workload call with
#     erlang:monotonic_time(microsecond) IN-PROCESS, printing both the
#     result (for the correctness diff) and the measured compute time.
#     OTP boot is excluded entirely -- no floor subtraction needed on the
#     erl side. Microsecond resolution is more than sufficient for even the
#     fastest workload (~1-2 ms observed on this host).
#
#     DREAM's compute is large enough (well above its own ~4ms floor) that
#     wall-minus-floor is already accurate for the DREAM side. DREAM
#     continues to use the wall-clock-minus-floor method. This asymmetry
#     is deliberate: both sides report real COMPUTE time, and the ratio
#     is exact (not a lower bound) for all workloads. The [C-floor] caveat
#     no longer applies.
#
#   * NOISE CONTROL: one warm-up run (discarded) per workload per VM,
#     then REPS timed runs; the harness reports the MEDIAN. Median, not
#     mean, to shrug off the occasional scheduler hiccup on a shared box.
#   * CORRECTNESS GUARD: the harness compares DREAM's stdout result
#     against erl's for each workload. A MISMATCH is a loud FAIL (a found
#     correctness bug is more valuable than a perf number) -- it does NOT
#     get papered over with a ratio.
#     erl runners emit two lines: "result: <val>" and "compute_us: <N>".
#     The harness extracts these separately; the correctness diff uses the
#     result value, the timing uses the compute_us value.
#
# COVERAGE (which workloads run on DREAM headless TODAY)
#   Covered (run cleanly via `dream run` single-shot + on `erl`):
#     * ring     -- process spawn + send + receive (ring of N procs).
#     * sieve    -- compute-bound list sieve of Eratosthenes.
#     * factorial-- function-call / recursion / bignum hot path.
#     * fib      -- pure function-call / recursion, fixnum only (no bignum).
#                   Isolates the plain call/recursion cost that factorial
#                   conflates with bignum arithmetic. fib(N) for moderate N
#                   stays in small-integer range; result compared directly
#                   (not digit-count) since it is a plain integer.
#     * gen_server ping-pong -- spawn gen_server, loop N times calling
#       increment/1, then get_count/1 + stop/1. Exercises cross-module lazy
#       loading (g1_counter + OTP gen_server stack). Requires --pa dirs on
#       both VMs so the OTP stack is on the code path. gen_server stack
#       loaded lazily by DREAM's D1b ensure_module_loaded hook (same as
#       daemon); no pre-loading, just --pa pointing at fixtures + otp dir.
#     * mutual    -- rec_mutual:mf/1, fib-like MUTUAL (SCC) recursion (S3d).
#     * tailchain -- jit_tailchain:run/1, a 2-function mutual TAIL cycle (native tail-cycle SCC).
#     * callext   -- jit_callext_a:run/2, cross-module call_ext per iteration (S7).
#       The last three are the v0.7 JIT call-path levers -- the OTP-ratio
#       companions to the criterion JIT-vs-interp A/B in
#       crates/dreamvm/benches/jit_call_paths.rs. See
#       docs/perf/quiet-host-measurement.md for the full measurement runbook.
#
# USAGE
#   scripts/perf-throughput.sh            # build (if needed) + measure
#   REPS=11 scripts/perf-throughput.sh    # more reps for a tighter median
#   DREAM_BIN=/path/to/dreamvm-cli scripts/perf-throughput.sh
#
# ENV OVERRIDES
#   REPS      timed runs per workload per VM (default 7; median reported).
#   WARMUP    warm-up runs discarded before timing (default 1).
#   DREAM_BIN path to the release `dreamvm-cli` binary (default: build it).
#   FIXTURES  dir holding the committed `.beam` fixtures.
#   BAR       the pass/fail ratio threshold (default 1.5 per performance-bar.md).
#
# EXIT STATUS
#   0  every covered workload was measured AND DREAM produced the same
#      result as erl on each. (Perf pass/fail is REPORTED, not enforced --
#      a >1.5x ratio is a finding for the operator, not a harness error.)
#   1  a correctness mismatch (DREAM result != erl result) on any workload,
#      or a setup failure (missing toolchain / build failure).
#
set -uo pipefail

# ---------------------------------------------------------------------------
# Locate the repo root (this script lives in <root>/scripts/).
# ---------------------------------------------------------------------------
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

REPS="${REPS:-7}"
WARMUP="${WARMUP:-1}"
BAR="${BAR:-1.5}"
FIXTURES="${FIXTURES:-$ROOT/crates/dreamvm-test-fixtures/fixtures}"

# ---------------------------------------------------------------------------
# Tooling preflight.
# ---------------------------------------------------------------------------
fail() { echo "perf-throughput: $*" >&2; exit 1; }

command -v mise >/dev/null 2>&1 || fail "mise not found on PATH (needed for the pinned erl)"
mise exec -- erl -version >/dev/null 2>&1 || fail "mise erl not runnable; run 'mise install'"

OTP_REL="$(mise exec -- erl -noshell -eval \
  'io:format("~s",[erlang:system_info(otp_release)]), halt().' 2>/dev/null)"

[ -d "$FIXTURES" ] || fail "fixtures dir not found: $FIXTURES"

# Resolve / build the DREAM release binary.
if [ -n "${DREAM_BIN:-}" ]; then
  [ -x "$DREAM_BIN" ] || fail "DREAM_BIN is not executable: $DREAM_BIN"
else
  echo "perf-throughput: building release dreamvm-cli (this can take a minute)..." >&2
  ( cd "$ROOT" && cargo build --release -p dreamvm-cli ) >&2 \
    || fail "release build of dreamvm-cli failed"
  TARGET_DIR="$(cd "$ROOT" && cargo metadata --no-deps --format-version 1 2>/dev/null \
    | python3 -c "import json,sys; print(json.load(sys.stdin)['target_directory'])")"
  DREAM_BIN="$TARGET_DIR/release/dreamvm"
  [ -x "$DREAM_BIN" ] || fail "built binary not found at $DREAM_BIN"
fi

# ---------------------------------------------------------------------------
# Timing core.
#
# time_once CMD...   -> echoes elapsed nanoseconds for one run; sets LAST_OUTPUT.
# median_ns N CMD... -> WARMUP discarded runs, then N timed runs; echoes median.
# ---------------------------------------------------------------------------
LAST_OUTPUT=""

time_once() {
  local start end
  start="$(date +%s%N)"
  LAST_OUTPUT="$("$@" 2>/dev/null)"
  end="$(date +%s%N)"
  echo $(( end - start ))
}

median_ns() {
  local reps="$1"; shift
  local i
  for (( i = 0; i < WARMUP; i++ )); do
    LAST_OUTPUT="$("$@" 2>/dev/null)"
  done
  local samples=()
  for (( i = 0; i < reps; i++ )); do
    samples+=( "$(time_once "$@")" )
  done
  printf '%s\n' "${samples[@]}" | sort -n | awk '
    { a[NR] = $1 }
    END {
      n = NR
      if (n % 2 == 1) { print a[(n + 1) / 2] }
      else            { print int((a[n/2] + a[n/2 + 1]) / 2) }
    }'
}

ns_to_ms() { awk -v ns="$1" 'BEGIN { printf "%.2f", ns / 1000000.0 }'; }

# ---------------------------------------------------------------------------
# Startup floors.
# DREAM floor: subtracted from wall-clock to isolate DREAM compute.
# erl floor: measured for reporting (C-raw column) but NOT subtracted from
#   erl compute -- erl runners use erlang:monotonic_time in-process instead.
# ---------------------------------------------------------------------------
dream_floor_cmd() { "$DREAM_BIN" run "$FIXTURES/factorial.beam" 'factorial:fact/1' 0; }
erl_floor_cmd()   { mise exec -- erl -noshell -pa "$FIXTURES" -eval 'io:format("~p",[ok]), halt().'; }

echo "perf-throughput: measuring VM start-up floors..." >&2
DREAM_FLOOR_NS="$(median_ns "$REPS" dream_floor_cmd)"
ERL_FLOOR_NS="$(median_ns "$REPS" erl_floor_cmd)"

# compute_ns(raw_ns, floor_ns) -> max(raw - floor, 0)
sub_floor() { awk -v r="$1" -v f="$2" 'BEGIN { d = r - f; if (d < 0) d = 0; print d }'; }
# compute ratio dream / cbeam (handles cbeam ~ 0 -> "inf")
cratio() { awk -v d="$1" -v c="$2" 'BEGIN { if (c <= 0) print "inf"; else printf "%.2f", d / c }'; }
# within-bar test on COMPUTE: dream_compute / cbeam_compute <= BAR ?
within_bar() { awk -v d="$1" -v c="$2" -v bar="$BAR" 'BEGIN { exit !(c > 0 && d / c <= bar) }'; }

# ---------------------------------------------------------------------------
# Workload runners.
#
# DREAM runners (dream_*): echo one canonical result value to stdout.
#   DREAM's compute is large enough (well above its ~4ms floor) that
#   wall-clock-minus-floor gives an accurate compute figure.
#
# erl runners (erl_*): emit TWO lines:
#   result: <val>       -- the canonical result (for the correctness diff)
#   compute_us: <N>     -- in-process compute time (microseconds, monotonic)
#   OTP boot is outside the timer bracket, so no floor subtraction is
#   needed on the erl side. This replaces the old [C-floor] lower-bound
#   approach with an exact measurement.
#
# Sizes chosen so DREAM's compute clears its own ~4ms start-up floor.
# ---------------------------------------------------------------------------
RING_N=1000;  RING_K=50000     # 1000-proc ring, 50k token hops (K decrements per hop; hop count = K, not N*K)
SIEVE_N=16000                  # O(N^2)-ish list sieve; DREAM-heavy. The
                                # stack-overflow-abort at N>=~9500 (the JIT native
                                # recursion bounce) is FIXED by the JIT_STACK_RED_ZONE
                                # guard (dreamvm-jit-cranelift), so the row is back at
                                # its intended 16000 -- the size status.md's row-sizing
                                # note originally wanted but had to reject for the crash.
                                # Regression guard: dreamvm/tests/sieve_stack_overflow.rs.
FACT_BIG=50000                 # fact(50000): a long bignum-multiply chain
FIB_N=35                       # fib(35)=9227465; fixnum, no bignum; clears DREAM's 4ms floor
GENSERVER_N=10000              # 10,000 ping-pong rounds; clears DREAM's ~4ms floor
# v0.7 JIT call-path levers (companions to the criterion A/B in
# crates/dreamvm/benches/jit_call_paths.rs; see docs/perf/quiet-host-measurement.md).
MUTUAL_N=32                    # rec_mutual:mf(32)=2178309; fib-like MUTUAL (SCC) recursion (S3d)
TAILCHAIN_N=100000000          # jit_tailchain:run/1; 2-function mutual TAIL cycle (native tail-cycle SCC).
                               # Resized 5M -> 100M (2026-07-10): at 5M DREAM's raw wall fell TO the
                               # startup floor (D-cmp clamped to 0, a degenerate ratio). 100M matches
                               # the perf-counters.sh row sizing and puts DREAM compute well above
                               # floor jitter on both VMs.
CALLEXT_N=5000000              # jit_callext_a:run/2; cross-module call_ext per iteration (S7)
CALLEXT_BIF_N=5000000          # callext_bif_loop:run/2; BIF call_ext (erlang:++/2) per iteration

dream_ring()  { "$DREAM_BIN" run "$FIXTURES/ring.beam" 'ring:run/2' "$RING_N" "$RING_K"; }
erl_ring()    { mise exec -- erl -noshell -pa "$FIXTURES" -eval "
  T1 = erlang:monotonic_time(microsecond),
  R  = ring:run($RING_N, $RING_K),
  T2 = erlang:monotonic_time(microsecond),
  io:format(\"result: ~p~ncompute_us: ~p~n\", [R, T2 - T1]),
  halt()."; }

dream_sieve() { "$DREAM_BIN" run "$FIXTURES/sieve.beam" 'sieve:run/1' "$SIEVE_N" \
                  | tr -d '\n ' | awk -F',' '{ print NF }'; }
erl_sieve()   { mise exec -- erl -noshell -pa "$FIXTURES" -eval "
  T1 = erlang:monotonic_time(microsecond),
  R  = length(sieve:run($SIEVE_N)),
  T2 = erlang:monotonic_time(microsecond),
  io:format(\"result: ~p~ncompute_us: ~p~n\", [R, T2 - T1]),
  halt()."; }

# factorial: one call to factorial:fact(FACT_BIG). `dream run` calls a single
# MFA, so we pick an N big enough that the bignum-multiply chain clears the
# ~4ms floor in one call -- identical MFA, identical args, identical result on
# both VMs. We compare the DIGIT COUNT of the result (fact(50000) has ~213k
# digits): a compact equality check that still depends on the full computation.
dream_fact()  { "$DREAM_BIN" run "$FIXTURES/factorial.beam" 'factorial:fact/1' "$FACT_BIG" \
                  | awk '{ print length($0) }'; }   # digit-count of fact(FACT_BIG)
erl_fact()    { mise exec -- erl -noshell -pa "$FIXTURES" -eval "
  T1 = erlang:monotonic_time(microsecond),
  R  = length(integer_to_list(factorial:fact($FACT_BIG))),
  T2 = erlang:monotonic_time(microsecond),
  io:format(\"result: ~p~ncompute_us: ~p~n\", [R, T2 - T1]),
  halt()."; }

# fib: naive doubly-recursive Fibonacci. fib(FIB_N) stays in fixnum range
# (fib(35)=9227465 on 64-bit BEAM -- no bignum). Both VMs call the same MFA
# with the same arg and return the integer directly; we compare the integer
# verbatim (no digit-count trick needed -- it is a plain small integer).
# Isolates function-call / recursion cost without the bignum confound.
dream_fib()   { "$DREAM_BIN" run "$FIXTURES/fib.beam" 'fib:fib/1' "$FIB_N"; }
erl_fib()     { mise exec -- erl -noshell -pa "$FIXTURES" -eval "
  T1 = erlang:monotonic_time(microsecond),
  R  = fib:fib($FIB_N),
  T2 = erlang:monotonic_time(microsecond),
  io:format(\"result: ~p~ncompute_us: ~p~n\", [R, T2 - T1]),
  halt()."; }

# gen_server ping-pong: spawn a gen_server-backed counter (g1_counter), loop
# GENSERVER_N times calling increment/1, then get_count/1, then stop/1.
# Returns the final count (= GENSERVER_N). Both VMs need --pa pointing at the
# fixtures flat dir (for g1_counter.beam + ping_pong_bench.beam) AND the otp
# subdir (for gen_server, gen, proc_lib, etc.).  The result is the integer
# GENSERVER_N on both VMs; compared verbatim (no digit-count needed).
dream_genserver() { "$DREAM_BIN" run "$FIXTURES/ping_pong_bench.beam" \
                      'ping_pong_bench:run/1' "$GENSERVER_N" \
                      --pa "$FIXTURES" --pa "$FIXTURES/otp"; }
erl_genserver()   { mise exec -- erl -noshell \
                      -pa "$FIXTURES" -pa "$FIXTURES/otp" -eval "
  T1 = erlang:monotonic_time(microsecond),
  R  = ping_pong_bench:run($GENSERVER_N),
  T2 = erlang:monotonic_time(microsecond),
  io:format(\"result: ~p~ncompute_us: ~p~n\", [R, T2 - T1]),
  halt()."; }

# mutual recursion: rec_mutual:mf/1 -- a fib-like MUTUAL (SCC) non-tail
# recursion (mf/mg call each other AND themselves). Exponential call volume,
# bounded depth (~N), so mf(32) clears DREAM's ~4ms floor safely. Isolates the
# S3d native mutual-recursion lever. Result is a plain fixnum (mf(32)=2178309).
dream_mutual() { "$DREAM_BIN" run "$FIXTURES/rec_mutual.beam" 'rec_mutual:mf/1' "$MUTUAL_N"; }
erl_mutual()   { mise exec -- erl -noshell -pa "$FIXTURES" -eval "
  T1 = erlang:monotonic_time(microsecond),
  R  = rec_mutual:mf($MUTUAL_N),
  T2 = erlang:monotonic_time(microsecond),
  io:format(\"result: ~p~ncompute_us: ~p~n\", [R, T2 - T1]),
  halt()."; }

# general tail-call CYCLE: jit_tailchain:run/1 -- ping tail-calls pong tail-calls
# ping, a 2-function mutual TAIL recursion (each a call_only to a DIFFERENT
# local function). Native via the tail-call-cycle increment (a recursion SCC
# over CallOnly edges, budget-checked native tail calls with burst-unwind),
# distinct from the S3b self-tail loop. run(N)=N; a tight tail cycle with zero
# frame growth, so a large N is stack-safe and clears the floor.
dream_tailchain() { "$DREAM_BIN" run "$FIXTURES/jit_tailchain.beam" 'jit_tailchain:run/1' "$TAILCHAIN_N"; }
erl_tailchain()   { mise exec -- erl -noshell -pa "$FIXTURES" -eval "
  T1 = erlang:monotonic_time(microsecond),
  R  = jit_tailchain:run($TAILCHAIN_N),
  T2 = erlang:monotonic_time(microsecond),
  io:format(\"result: ~p~ncompute_us: ~p~n\", [R, T2 - T1]),
  halt()."; }

# cross-module CallExt loop: jit_callext_a:run/2 -- a self-tail loop whose body
# makes ONE cross-module call_ext into jit_callext_b:add/2 per iteration (S7).
# run(N,0)=sum(1..N); fixnum for N up to ~1.5e9. --pa lets DREAM lazy-load the
# jit_callext_b callee. The loop runs NATIVE end-to-end (raw CallExt hot state
# landed 2026-07-08; the 2026-07-10 epoch-inline profile shows jit_run_2_1 at
# 66% with no per-iteration shim) -- this row now measures native cross-module
# call quality plus the scheduler region re-entry seam.
dream_callext() { "$DREAM_BIN" run "$FIXTURES/jit_callext_a.beam" 'jit_callext_a:run/2' \
                    "$CALLEXT_N" 0 --pa "$FIXTURES"; }
erl_callext()   { mise exec -- erl -noshell -pa "$FIXTURES" -eval "
  T1 = erlang:monotonic_time(microsecond),
  R  = jit_callext_a:run($CALLEXT_N, 0),
  T2 = erlang:monotonic_time(microsecond),
  io:format(\"result: ~p~ncompute_us: ~p~n\", [R, T2 - T1]),
  halt()."; }

# BIF call_ext resolution loop: callext_bif_loop:run/2 -- a self-tail loop
# whose body makes ONE call_ext erlang:++/2 (a BIF emitted as call_ext, not
# gc_bif) per iteration. Unlike the `callext` row (which resolves to a USER
# module and falls through the static BifTable), this row's MFA HITS the
# static BifTable, so it is the end-to-end signal for the per-call BIF-
# resolution cost the ExtFunc::bif_ref cache targets. Acc stays single-cell
# (Acc ++ [] is identity), so the body is trivial.
dream_callext_bif() { "$DREAM_BIN" run "$FIXTURES/callext_bif_loop.beam" \
                        'callext_bif_loop:run/2' "$CALLEXT_BIF_N" "[0]"; }
erl_callext_bif()   { mise exec -- erl -noshell -pa "$FIXTURES" -eval "
  T1 = erlang:monotonic_time(microsecond),
  R  = callext_bif_loop:run($CALLEXT_BIF_N, [0]),
  T2 = erlang:monotonic_time(microsecond),
  io:format(\"result: ~p~ncompute_us: ~p~n\", [R, T2 - T1]),
  halt()."; }

# us_to_ns: convert microseconds to nanoseconds (integer, for ratio arithmetic).
us_to_ns() { awk -v us="$1" 'BEGIN { print int(us * 1000) }'; }
# us_to_ms: format microseconds as ms with 2 decimal places.
us_to_ms() { awk -v us="$1" 'BEGIN { printf "%.2f", us / 1000.0 }'; }

# ---------------------------------------------------------------------------
# Drive one workload: measure both VMs, guard correctness, report ratios.
# Args: label  dream_fn  erl_fn
#
# DREAM side: wall-clock minus floor -> compute in ns (floor-subtraction).
# erl  side: in-process erlang:monotonic_time(microsecond) -> exact compute.
#            erl runners emit "result: <val>" + "compute_us: <N>"; this
#            function parses them separately.
# ---------------------------------------------------------------------------
MISMATCH=0
ROWS=()

run_workload() {
  local label="$1" dfn="$2" efn="$3"

  # ---- DREAM ---------------------------------------------------------------
  # Run once to capture the result value (LAST_OUTPUT in median_ns subshells
  # does not propagate to the parent scope -- direct capture is required).
  local d_out
  d_out="$("$dfn" 2>/dev/null)"
  # Wall-clock median (REPS timed runs after WARMUP discards).
  local d_raw
  d_raw="$(median_ns "$REPS" "$dfn")"
  # Startup-subtracted compute (DREAM's compute >> its ~4ms floor).
  local d_comp
  d_comp="$(sub_floor "$d_raw" "$DREAM_FLOOR_NS")"

  # ---- erl -----------------------------------------------------------------
  # Run the erl workload REPS + WARMUP times; collect both wall-clock samples
  # (for C-raw) and in-process compute_us samples (for C-cmp).
  # Simultaneously capture the first run's output for the correctness diff.
  local c_wall_samples=() c_comp_us_samples=()
  local c_full_out="" i
  for (( i = 0; i < WARMUP; i++ )); do
    local _w; _w="$("$efn" 2>/dev/null)"
  done
  for (( i = 0; i < REPS; i++ )); do
    local run_start run_end run_out run_us
    run_start="$(date +%s%N)"
    run_out="$("$efn" 2>/dev/null)"
    run_end="$(date +%s%N)"
    c_wall_samples+=( $(( run_end - run_start )) )
    run_us="$(echo "$run_out" | awk '/^compute_us: / { sub(/^compute_us: /, ""); print; exit }')"
    [ -n "$run_us" ] && c_comp_us_samples+=( "$run_us" )
    [ -z "$c_full_out" ] && c_full_out="$run_out"   # keep first non-empty output
  done

  # Median wall-clock for C-raw column.
  local c_raw
  c_raw="$(printf '%s\n' "${c_wall_samples[@]}" | sort -n | awk '
    { a[NR] = $1 }
    END {
      n = NR
      if (n % 2 == 1) { print a[(n + 1) / 2] }
      else            { print int((a[n/2] + a[n/2 + 1]) / 2) }
    }')"

  # Extract correctness-diff result from erl's "result: <val>" line.
  local c_result
  c_result="$(echo "$c_full_out" | awk '/^result: / { sub(/^result: /, ""); print; exit }')"

  # ---- Correctness guard ---------------------------------------------------
  local d_trim c_trim mism=0
  d_trim="$(echo "$d_out" | tr -d '[:space:]')"
  c_trim="$(echo "$c_result" | tr -d '[:space:]')"
  if [ "$d_trim" != "$c_trim" ]; then
    MISMATCH=1; mism=1
    echo "perf-throughput: CORRECTNESS MISMATCH on $label:" >&2
    echo "  DREAM result: $d_out" >&2
    echo "  erl   result: $c_result" >&2
  fi

  # ---- erl compute ---------------------------------------------------------
  # Median of in-process compute_us samples (OTP boot outside the bracket).
  local c_comp_us c_comp c_cmp_ms
  if [ "${#c_comp_us_samples[@]}" -gt 0 ]; then
    c_comp_us="$(printf '%s\n' "${c_comp_us_samples[@]}" | sort -n | awk '
      { a[NR] = $1 }
      END {
        n = NR
        if (n % 2 == 1) { print a[(n + 1) / 2] }
        else            { print int((a[n/2] + a[n/2 + 1]) / 2) }
      }')"
    c_comp="$(us_to_ns "$c_comp_us")"
    c_cmp_ms="$(us_to_ms "$c_comp_us")"
  else
    # Fallback: if compute_us parse failed, use wall-minus-floor.
    c_comp="$(sub_floor "$c_raw" "$ERL_FLOOR_NS")"
    c_cmp_ms="$(ns_to_ms "$c_comp")"
    echo "perf-throughput: WARNING: no compute_us samples for $label; using floor-subtracted fallback." >&2
  fi

  # ---- Output row ----------------------------------------------------------
  local r verdict
  r="$(cratio "$d_comp" "$c_comp")"
  if [ "$mism" -eq 1 ]; then
    verdict="FAIL(result)"
  elif within_bar "$d_comp" "$c_comp"; then
    verdict="PASS"
  else
    verdict="FAIL(>${BAR}x)"
  fi

  ROWS+=( "$(printf '%-11s | %8s | %8s | %8s | %8s | %7s | %s' \
              "$label" \
              "$(ns_to_ms "$d_raw")" "$(ns_to_ms "$c_raw")" \
              "$(ns_to_ms "$d_comp")" "$c_cmp_ms" \
              "$r" "$verdict")" )
}

# ---------------------------------------------------------------------------
# Run.
# ---------------------------------------------------------------------------
echo
echo "perf-throughput: DREAM-vs-C-BEAM wall-clock oracle"
echo "  bin        : $DREAM_BIN (release)"
echo "  erl        : mise OTP $OTP_REL"
echo "  fixtures   : $FIXTURES"
echo "  reps       : $REPS timed (median), $WARMUP warm-up; bar = ${BAR}x (on COMPUTE)"
echo "  host       : $(uname -sm), $(nproc) CPUs"
echo "  DREAM floor: $(ns_to_ms "$DREAM_FLOOR_NS") ms (subtracted from D-cmp); erl uses in-process timer (erl floor not subtracted)"
echo "  sizes      : ring($RING_N,$RING_K)  sieve($SIEVE_N)  factorial($FACT_BIG)  fib($FIB_N)  gen_server($GENSERVER_N)"
echo "             : mutual($MUTUAL_N)  tailchain($TAILCHAIN_N)  callext($CALLEXT_N)  callext_bif($CALLEXT_BIF_N)"
echo

run_workload "ring"       dream_ring      erl_ring
run_workload "sieve"      dream_sieve     erl_sieve
run_workload "factorial"  dream_fact      erl_fact
run_workload "fib"        dream_fib       erl_fib
run_workload "gen_server" dream_genserver erl_genserver
run_workload "mutual"     dream_mutual    erl_mutual
run_workload "tailchain"  dream_tailchain erl_tailchain
run_workload "callext"    dream_callext   erl_callext
run_workload "callext_bif" dream_callext_bif erl_callext_bif

echo "workload    | D-raw ms | C-raw ms | D-cmp ms | C-cmp ms | ratio   | within-${BAR}x?"
echo "------------+----------+----------+----------+----------+---------+----------------"
printf '%s\n' "${ROWS[@]}"
echo
echo "  D-raw/C-raw = full from-process wall-clock (includes VM boot; honest"
echo "    'cold operator run' number, but NOT the bar -- boot swamps compute)."
echo "  D-cmp ms   = DREAM startup-subtracted compute (D-raw minus DREAM floor)."
echo "  C-cmp ms   = erl IN-PROCESS compute (erlang:monotonic_time; OTP boot excluded)."
echo "  ratio       = D-cmp / C-cmp -- THIS is the perf-bar number (<= ${BAR} PASSES)."
echo "  Note: C-cmp is exact (no floor caveat). D-cmp uses wall-minus-floor because"
echo "    DREAM's compute dominates its floor; erl uses in-process timing because its"
echo "    compute is sub-noise-floor for several workloads. Both yield real COMPUTE."
echo

if [ "$MISMATCH" -ne 0 ]; then
  echo "perf-throughput: FAILED -- a DREAM result diverged from C BEAM (see above)." >&2
  exit 1
fi
echo "perf-throughput: done. All covered workloads produced matching results on both VMs."
