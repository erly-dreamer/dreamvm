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
#
#   * C-BEAM COMPUTE FLOOR CAVEAT. C BEAM is fast enough that for the
#     lighter microbenchmark sizes its compute lands BELOW the ~few-ms
#     measurement noise of a from-process timer (boot dominates). When
#     erl's startup-subtracted compute is at/under the noise floor, the
#     compute ratio is a LOWER BOUND on DREAM's disadvantage (DREAM is at
#     least this much slower; possibly more). The harness flags such rows
#     "[C-floor]" so the number is never over-read. For an exact in-VM
#     compute oracle you need an in-process timer on BOTH sides -- a
#     heavier rig; this from-process harness is the first, honest cut.
#
#   * NOISE CONTROL: one warm-up run (discarded) per workload per VM,
#     then REPS timed runs; the harness reports the MEDIAN. Median, not
#     mean, to shrug off the occasional scheduler hiccup on a shared box.
#   * CORRECTNESS GUARD: the harness compares DREAM's stdout result
#     against erl's for each workload. A MISMATCH is a loud FAIL (a found
#     correctness bug is more valuable than a perf number) -- it does NOT
#     get papered over with a ratio.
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
  DREAM_BIN="$TARGET_DIR/release/dreamvm-cli"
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
# Startup floors -- measured once, subtracted from every workload to isolate
# COMPUTE. A trivial call on each VM: factorial(0) on DREAM, an io:format on
# erl (both do the minimum: boot, run nothing, halt).
# ---------------------------------------------------------------------------
dream_floor_cmd() { "$DREAM_BIN" run "$FIXTURES/factorial.beam" 'factorial:fact/1' 0; }
erl_floor_cmd()   { mise exec -- erl -noshell -pa "$FIXTURES" -eval 'io:format("~p",[ok]), halt().'; }

echo "perf-throughput: measuring VM start-up floors..." >&2
DREAM_FLOOR_NS="$(median_ns "$REPS" dream_floor_cmd)"
ERL_FLOOR_NS="$(median_ns "$REPS" erl_floor_cmd)"

# Below this many ns of measured compute, a from-process timer is in the
# noise (boot/teardown jitter). Rows at/under it on the C-BEAM side are
# flagged [C-floor]: the ratio is a lower bound on DREAM's disadvantage.
NOISE_FLOOR_NS=3000000   # 3 ms

# compute_ns(raw_ns, floor_ns) -> max(raw - floor, 0)
sub_floor() { awk -v r="$1" -v f="$2" 'BEGIN { d = r - f; if (d < 0) d = 0; print d }'; }
# compute ratio dream / cbeam (handles cbeam ~ 0 -> "inf")
cratio() { awk -v d="$1" -v c="$2" 'BEGIN { if (c <= 0) print "inf"; else printf "%.2f", d / c }'; }
# within-bar test on COMPUTE: dream_compute / cbeam_compute <= BAR ?
within_bar() { awk -v d="$1" -v c="$2" -v bar="$BAR" 'BEGIN { exit !(c > 0 && d / c <= bar) }'; }

# ---------------------------------------------------------------------------
# Workload runners. Each echoes one canonical result line for the diff.
#
# Sizes chosen so DREAM's compute clears its own ~4ms start-up floor. For
# C BEAM these same sizes often still land near its boot floor (it is that
# fast) -- those rows carry the [C-floor] caveat.
# ---------------------------------------------------------------------------
RING_N=1000;  RING_K=1000      # 1,000,000 hops
SIEVE_N=2000                   # O(N^2)-ish list sieve; DREAM-heavy
FACT_BIG=50000                 # fact(50000): a long bignum-multiply chain
FIB_N=35                       # fib(35)=9227465; fixnum, no bignum; clears DREAM's 4ms floor
GENSERVER_N=1000               # 1000 ping-pong rounds; clears DREAM's ~4ms floor

dream_ring()  { "$DREAM_BIN" run "$FIXTURES/ring.beam" 'ring:run/2' "$RING_N" "$RING_K"; }
erl_ring()    { mise exec -- erl -noshell -pa "$FIXTURES" -eval \
                  "io:format(\"~p\",[ring:run($RING_N,$RING_K)]), halt()."; }

dream_sieve() { "$DREAM_BIN" run "$FIXTURES/sieve.beam" 'sieve:run/1' "$SIEVE_N" \
                  | awk -F',' '{ print NF }'; }
erl_sieve()   { mise exec -- erl -noshell -pa "$FIXTURES" -eval \
                  "io:format(\"~p\",[length(sieve:run($SIEVE_N))]), halt()."; }

# factorial: one call to factorial:fact(FACT_BIG). `dream run` calls a single
# MFA, so we pick an N big enough that the bignum-multiply chain clears the
# ~4ms floor in one call -- identical MFA, identical args, identical result on
# both VMs. We compare the DIGIT COUNT of the result (fact(50000) has ~213k
# digits): a compact equality check that still depends on the full computation.
dream_fact()  { "$DREAM_BIN" run "$FIXTURES/factorial.beam" 'factorial:fact/1' "$FACT_BIG" \
                  | awk '{ print length($0) }'; }   # digit-count of fact(FACT_BIG)
erl_fact()    { mise exec -- erl -noshell -pa "$FIXTURES" -eval \
                  "io:format(\"~p\",[length(integer_to_list(factorial:fact($FACT_BIG)))]), halt()."; }

# fib: naive doubly-recursive Fibonacci. fib(FIB_N) stays in fixnum range
# (fib(35)=9227465 on 64-bit BEAM -- no bignum). Both VMs call the same MFA
# with the same arg and return the integer directly; we compare the integer
# verbatim (no digit-count trick needed -- it is a plain small integer).
# Isolates function-call / recursion cost without the bignum confound.
dream_fib()   { "$DREAM_BIN" run "$FIXTURES/fib.beam" 'fib:fib/1' "$FIB_N"; }
erl_fib()     { mise exec -- erl -noshell -pa "$FIXTURES" -eval \
                  "io:format(\"~p\",[fib:fib($FIB_N)]), halt()."; }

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
                      -pa "$FIXTURES" -pa "$FIXTURES/otp" -eval \
                      "io:format(\"~p\",[ping_pong_bench:run($GENSERVER_N)]), halt()."; }

# ---------------------------------------------------------------------------
# Drive one workload: measure both VMs, subtract floors, guard correctness.
# Args: label  dream_fn  erl_fn
# ---------------------------------------------------------------------------
MISMATCH=0
ROWS=()

run_workload() {
  local label="$1" dfn="$2" efn="$3"

  local d_raw d_out c_raw c_out
  d_raw="$(median_ns "$REPS" "$dfn")"; d_out="$LAST_OUTPUT"
  c_raw="$(median_ns "$REPS" "$efn")"; c_out="$LAST_OUTPUT"

  # Correctness guard (whitespace-trimmed equality).
  local d_trim c_trim mism=0
  d_trim="$(echo "$d_out" | tr -d '[:space:]')"
  c_trim="$(echo "$c_out" | tr -d '[:space:]')"
  if [ "$d_trim" != "$c_trim" ]; then
    MISMATCH=1; mism=1
    echo "perf-throughput: CORRECTNESS MISMATCH on $label:" >&2
    echo "  DREAM result: $d_out" >&2
    echo "  erl   result: $c_out" >&2
  fi

  # Startup-subtracted compute.
  local d_comp c_comp
  d_comp="$(sub_floor "$d_raw" "$DREAM_FLOOR_NS")"
  c_comp="$(sub_floor "$c_raw" "$ERL_FLOOR_NS")"

  local cfloor=""
  if [ "$c_comp" -le "$NOISE_FLOOR_NS" ]; then cfloor=" [C-floor]"; fi

  local r verdict
  r="$(cratio "$d_comp" "$c_comp")"
  if [ "$mism" -eq 1 ]; then
    verdict="FAIL(result)"
  elif within_bar "$d_comp" "$c_comp"; then
    verdict="PASS${cfloor}"
  else
    verdict="FAIL(>${BAR}x)${cfloor}"
  fi

  ROWS+=( "$(printf '%-11s | %8s | %8s | %8s | %8s | %7s | %s' \
              "$label" \
              "$(ns_to_ms "$d_raw")" "$(ns_to_ms "$c_raw")" \
              "$(ns_to_ms "$d_comp")" "$(ns_to_ms "$c_comp")" \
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
echo "  floors     : DREAM $(ns_to_ms "$DREAM_FLOOR_NS") ms boot, erl $(ns_to_ms "$ERL_FLOOR_NS") ms boot (subtracted)"
echo "  sizes      : ring($RING_N,$RING_K)  sieve($SIEVE_N)  factorial($FACT_BIG)  fib($FIB_N)  gen_server($GENSERVER_N)"
echo

run_workload "ring"       dream_ring      erl_ring
run_workload "sieve"      dream_sieve     erl_sieve
run_workload "factorial"  dream_fact      erl_fact
run_workload "fib"        dream_fib       erl_fib
run_workload "gen_server" dream_genserver erl_genserver

echo "workload    | D-raw ms | C-raw ms | D-cmp ms | C-cmp ms | ratio   | within-${BAR}x?"
echo "------------+----------+----------+----------+----------+---------+----------------"
printf '%s\n' "${ROWS[@]}"
echo
echo "  D-raw/C-raw = full from-process wall-clock (includes VM boot; honest"
echo "    'cold operator run' number, but NOT the bar -- boot swamps compute)."
echo "  D-cmp/C-cmp = startup-subtracted COMPUTE (raw minus that VM's boot floor)."
echo "  ratio       = D-cmp / C-cmp -- THIS is the perf-bar number (<= ${BAR} PASSES)."
echo "  [C-floor]   = erl's compute is at/under the ~3ms from-process noise floor;"
echo "                the ratio is a LOWER BOUND on DREAM's disadvantage (>= shown)."
echo

if [ "$MISMATCH" -ne 0 ]; then
  echo "perf-throughput: FAILED -- a DREAM result diverged from C BEAM (see above)." >&2
  exit 1
fi
echo "perf-throughput: done. All covered workloads produced matching results on both VMs."
