#!/usr/bin/env bash
#
# soak.sh -- DREAM VM-core stress and soak loop.
#
# WHAT THIS IS
#   Runs DREAM under sustained, varied churn on the default build and surfaces
#   stability / correctness defects that only appear under
#   load: memory leaks, GC corruption, lost messages, lost DOWN/EXIT signals,
#   scheduler wedges, and process-table leaks. This is a manual VM-core churn
#   soak rig (not part of preflight). It exercises committed `.beam` fixtures
#   through `dreamvm run`, so it runs in minutes and needs no cluster.
#
# WORKLOADS (all committed `.beam` fixtures, same input on DREAM and OTP)
#   1. spawn churn      soak_spawn_churn:run/2  -- millions of short-lived
#                       spawn_monitor children; checks DOWN delivery + process
#                       table returns to baseline (no zombie leak).
#   2. mailbox flood    soak_mailbox:run/2      -- many-to-one message flood;
#                       checks no message loss + per-sender FIFO ordering.
#   3. ETS churn        soak_ets_churn:run/2    -- bounded set/ordered_set/bag
#                       insert/delete/lookup churn; checks round-trip integrity
#                       + bounded residency (no leaked tuples).
#   4. GC churn         soak_gc_churn:run/2     -- build + discard large
#                       lists/maps/binaries; checks data integrity across many
#                       collections + that GC actually fired.
#   5. closure churn    soak_closure_churn:run/2 -- env-capturing closures
#                       crossing spawn boundaries; checks checksum integrity
#                       and root-set safety.
#   6. ring             ring:run/2              -- N-proc ring, K token hops;
#                       scheduler + wakeup/park churn (wakeup-loss wedge area);
#                       hop count vs OTP, hang/non-zero rc = wedge.
#
# CORRECTNESS DISCIPLINE (ADR 0008 / BEAM-compat)
#   Each workload's return value is a deterministic anchor. The script runs
#   the same fixture and arguments on the mise-pinned OTP `erl` and asserts DREAM's
#   output matches, except for fields documented as VM-internal (the GC count
#   delta and process-count drift transient -- see per-workload notes).  A
#   mismatch is a correctness defect; a non-zero exit, timeout, or abort is a
#   stability defect. Both are reported clearly.
#
# LEAK DETECTION
#   `dreamvm run` starts a fresh VM for each MFA, so leak detection samples peak
#   RSS at an increasing
#   problem size: if per-unit RSS is flat across the size ladder the VM is
#   reclaiming; if it grows super-linearly that is a leak.  Within a single
#   run, RSS is sampled on a fixed interval to /proc/<pid>/status (VmRSS), and
#   the max is reported.
#
# USAGE
#   scripts/soak.sh                 # build (if needed) + run all workloads
#   SCALE=quick scripts/soak.sh     # fast smoke (small N)
#   SCALE=full  scripts/soak.sh     # heavier churn (default)
#   DREAMVM_BIN=/path/to/dreamvm scripts/soak.sh
#
# ENV OVERRIDES
#   SCALE      quick | full (default full).
#   DREAMVM_BIN  path to a release dreamvm binary (default: build it).
#   FIXTURES   dir holding the committed `.beam` fixtures.
#   RUN_TIMEOUT maximum seconds for the erl startup probe and for each DREAM
#               or reference OTP invocation (default 300).
#
# EXIT STATUS
#   0   all workloads passed (correct output, clean exit, no leak signal).
#   1   setup failure (toolchain / build / missing fixture).
#   2   one or more workloads surfaced a defect (mismatch / crash / leak).
#
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
SCALE="${SCALE:-full}"
FIXTURES="${FIXTURES:-$ROOT/crates/dreamvm-test-support/fixtures}"
RUN_TIMEOUT="${RUN_TIMEOUT:-300}"

fail() { echo "soak: $*" >&2; exit 1; }

command -v mise >/dev/null 2>&1 || fail "mise not found on PATH (needed for the pinned erl)"
[ -d "$FIXTURES" ] || fail "fixtures dir not found: $FIXTURES"
[ -f /proc/self/status ] || fail "/proc/self/status not readable -- harness requires Linux"
[[ "$RUN_TIMEOUT" =~ ^[1-9][0-9]*$ ]] || fail "RUN_TIMEOUT must be a positive integer"
case "$SCALE" in
  quick|full) ;;
  *) fail "SCALE must be 'quick' or 'full' (got '$SCALE')" ;;
esac

# Resolve / build the DREAM release binary.
if [ -n "${DREAMVM_BIN:-}" ]; then
  [ -x "$DREAMVM_BIN" ] || fail "DREAMVM_BIN is not executable: $DREAMVM_BIN"
else
  echo "soak: building release dreamvm-cli (cold build can take a minute)..." >&2
  ( cd "$ROOT" && cargo build --release -p dreamvm-cli ) >&2 \
    || fail "release build of dreamvm-cli failed"
  TARGET_DIR="$(cd "$ROOT" && cargo metadata --no-deps --format-version 1 2>/dev/null \
    | python3 -c "import json,sys; print(json.load(sys.stdin)['target_directory'])")"
  DREAMVM_BIN="$TARGET_DIR/release/dreamvm"
  [ -x "$DREAMVM_BIN" ] || fail "built binary not found at $DREAMVM_BIN"
fi

# One bounded startup probe: proves the pinned erl runs and reports its release.
OTP_REL="$(timeout -k 5 "$RUN_TIMEOUT" mise exec -- erl -noshell -eval \
  'io:format("~s",[erlang:system_info(otp_release)]), halt().' 2>/dev/null </dev/null)" \
  || fail "mise erl not runnable within ${RUN_TIMEOUT}s; run 'mise install'"

# Scale parameters.  `full` is sized to push real churn (millions of spawns,
# hundreds of thousands of messages) while staying within a few minutes and a
# considerate memory footprint.
if [ "$SCALE" = quick ]; then
  SPAWN_BATCHES=20;  SPAWN_PER=200      # 4k spawns
  MBOX_PROD=20;      MBOX_PER=2000      # 40k messages
  ETS_ROUNDS=20;     ETS_KEYS=500       # 30k ops/table
  GC_ROUNDS=20;      GC_SIZE=2000
  CLO_ROUNDS=50;     CLO_PER=200        # 10k env-capturing closures
  RING_N=500;        RING_K=20000       # 500-proc ring, 20k token hops
  LADDER="200 400"                      # leak-ladder spawn batch sizes
else
  SPAWN_BATCHES=200; SPAWN_PER=500      # 100k spawns per run
  MBOX_PROD=50;      MBOX_PER=5000      # 250k messages
  ETS_ROUNDS=200;    ETS_KEYS=1000      # 600k ops/table
  GC_ROUNDS=300;     GC_SIZE=4000
  CLO_ROUNDS=300;    CLO_PER=400        # 120k env-capturing closures
  RING_N=2000;       RING_K=200000      # 2k-proc ring, 200k token hops
  LADDER="500 1000 2000"                # leak-ladder spawn batch sizes
fi

PASS=0; FAIL=0
note_pass() { echo "  RESULT: PASS -- $*"; PASS=$((PASS+1)); }
note_fail() { echo "  RESULT: FAIL -- $*" >&2; FAIL=$((FAIL+1)); }

# ---------------------------------------------------------------------------
# run_dream FIXTURE MFA ARGS...  -> sets DREAM_OUT, DREAM_RC, DREAM_RSS_KB
#   Backgrounds the VM, samples VmRSS to peak while it runs, captures output.
# ---------------------------------------------------------------------------
run_dream() {
  local beam="$1"; local mfa="$2"; shift 2
  local out; out=$(mktemp)
  "$DREAMVM_BIN" run "$beam" "$mfa" "$@" >"$out" 2>&1 &
  local pid=$!
  local peak=0
  local deadline=$((SECONDS + RUN_TIMEOUT)) timed_out=0
  while kill -0 "$pid" 2>/dev/null; do
    if [ "$SECONDS" -ge "$deadline" ]; then
      timed_out=1
      kill -TERM "$pid" 2>/dev/null || true
      sleep 1
      kill -KILL "$pid" 2>/dev/null || true
      break
    fi
    local rss
    rss=$(awk '/^VmRSS:/{print $2}' "/proc/$pid/status" 2>/dev/null)
    if [ -n "$rss" ] && [ "$rss" -gt "$peak" ] 2>/dev/null; then peak=$rss; fi
    sleep 0.05
  done
  wait "$pid"; DREAM_RC=$?
  [ "$timed_out" = 1 ] && DREAM_RC=124
  DREAM_OUT=$(cat "$out"); rm -f "$out"
  DREAM_RSS_KB=$peak
}

# run_otp MFA_CALL -> sets OTP_OUT, OTP_RC (124 when RUN_TIMEOUT expires).
# The fixtures go after the OTP libraries (-pz): the fixture set carries
# modules such as `global` that would otherwise shadow kernel's own.
run_otp() {
  local call="$1"
  OTP_OUT=$(timeout -k 5 "$RUN_TIMEOUT" mise exec -- erl -noshell -pz "$FIXTURES" \
    -eval "io:format(\"~p\", [$call]), halt()." 2>&1 </dev/null)
  OTP_RC=$?
}

echo
echo "soak: DREAM VM-core stress and soak loop"
echo "  bin      : $DREAMVM_BIN"
echo "  erl      : mise OTP $OTP_REL"
echo "  fixtures : $FIXTURES"
echo "  scale    : $SCALE"
echo "  host     : $(uname -sm), $(nproc) CPUs"
echo

# ===========================================================================
# 1. SPAWN CHURN
# ===========================================================================
echo "[1] spawn churn -- soak_spawn_churn:run($SPAWN_BATCHES, $SPAWN_PER)"
echo "    ($((SPAWN_BATCHES*SPAWN_PER)) short-lived spawn_monitor children)"
run_dream "$FIXTURES/soak_spawn_churn.beam" 'soak_spawn_churn:run/2' "$SPAWN_BATCHES" "$SPAWN_PER"
run_otp "soak_spawn_churn:run($SPAWN_BATCHES, $SPAWN_PER)"
echo "    DREAM rc=$DREAM_RC peakRSS=${DREAM_RSS_KB}kB out=$DREAM_OUT"
echo "    OTP   out=$OTP_OUT"
if [ "$DREAM_RC" -ne 0 ]; then
  note_fail "spawn churn: DREAM exited rc=$DREAM_RC (abort/crash) -- $DREAM_OUT"
elif [ "$OTP_RC" -ne 0 ]; then
  note_fail "spawn churn: reference OTP exited rc=$OTP_RC -- $OTP_OUT"
elif [ "$DREAM_OUT" = "$OTP_OUT" ]; then
  note_pass "spawn churn: DOWN count + process-drift match OTP exactly ($DREAM_OUT)"
else
  note_fail "spawn churn: output mismatch vs OTP. DREAM=$DREAM_OUT OTP=$OTP_OUT"
fi
echo

# ===========================================================================
# 2. MAILBOX FLOOD
# ===========================================================================
echo "[2] mailbox flood -- soak_mailbox:run($MBOX_PROD, $MBOX_PER)"
echo "    ($((MBOX_PROD*MBOX_PER)) messages many-to-one, FIFO checked)"
run_dream "$FIXTURES/soak_mailbox.beam" 'soak_mailbox:run/2' "$MBOX_PROD" "$MBOX_PER"
run_otp "soak_mailbox:run($MBOX_PROD, $MBOX_PER)"
echo "    DREAM rc=$DREAM_RC peakRSS=${DREAM_RSS_KB}kB out=$DREAM_OUT"
echo "    OTP   out=$OTP_OUT"
if [ "$DREAM_RC" -ne 0 ]; then
  note_fail "mailbox flood: DREAM exited rc=$DREAM_RC -- $DREAM_OUT"
elif [ "$OTP_RC" -ne 0 ]; then
  note_fail "mailbox flood: reference OTP exited rc=$OTP_RC -- $OTP_OUT"
elif [ "$DREAM_OUT" = "$OTP_OUT" ]; then
  note_pass "mailbox flood: no message loss + FIFO held, matches OTP ($DREAM_OUT)"
else
  note_fail "mailbox flood: output mismatch vs OTP. DREAM=$DREAM_OUT OTP=$OTP_OUT"
fi
echo

# ===========================================================================
# 3. ETS CHURN
# ===========================================================================
echo "[3] ETS churn -- soak_ets_churn:run($ETS_ROUNDS, $ETS_KEYS)"
echo "    ($((ETS_ROUNDS*ETS_KEYS)) ops/table over set/ordered_set/bag)"
run_dream "$FIXTURES/soak_ets_churn.beam" 'soak_ets_churn:run/2' "$ETS_ROUNDS" "$ETS_KEYS"
run_otp "soak_ets_churn:run($ETS_ROUNDS, $ETS_KEYS)"
echo "    DREAM rc=$DREAM_RC peakRSS=${DREAM_RSS_KB}kB out=$DREAM_OUT"
echo "    OTP   out=$OTP_OUT"
if [ "$DREAM_RC" -ne 0 ]; then
  note_fail "ETS churn: DREAM exited rc=$DREAM_RC -- $DREAM_OUT"
elif [ "$OTP_RC" -ne 0 ]; then
  note_fail "ETS churn: reference OTP exited rc=$OTP_RC -- $OTP_OUT"
elif [ "$DREAM_OUT" = "$OTP_OUT" ]; then
  note_pass "ETS churn: checksum + bounded residency match OTP ($DREAM_OUT)"
else
  note_fail "ETS churn: output mismatch vs OTP. DREAM=$DREAM_OUT OTP=$OTP_OUT"
fi
echo

# ===========================================================================
# 4. GC CHURN
#   GcDelta (the minor_gcs count) is VM-internal and need not match OTP; we
#   assert the CHECKSUM matches (data integrity across GC) and GcDelta > 0
#   (GC actually fired).  So we compare the leading {ok, Checksum, _} prefix.
# ===========================================================================
echo "[4] GC churn -- soak_gc_churn:run($GC_ROUNDS, $GC_SIZE)"
echo "    (build + discard large list/map/binary each round; many collections)"
run_dream "$FIXTURES/soak_gc_churn.beam" 'soak_gc_churn:run/2' "$GC_ROUNDS" "$GC_SIZE"
run_otp "soak_gc_churn:run($GC_ROUNDS, $GC_SIZE)"
echo "    DREAM rc=$DREAM_RC peakRSS=${DREAM_RSS_KB}kB out=$DREAM_OUT"
echo "    OTP   out=$OTP_OUT"
# Extract checksum (2nd element) and GcDelta (3rd) from {ok,Checksum,GcDelta}.
DREAM_CK=$(echo "$DREAM_OUT" | sed -nE 's/^\{ok,([0-9]+),([0-9-]+)\}$/\1/p')
OTP_CK=$(echo "$OTP_OUT"   | sed -nE 's/^\{ok,([0-9]+),([0-9-]+)\}$/\1/p')
DREAM_GC=$(echo "$DREAM_OUT" | sed -nE 's/^\{ok,([0-9]+),([0-9-]+)\}$/\2/p')
if [ "$DREAM_RC" -ne 0 ]; then
  note_fail "GC churn: DREAM exited rc=$DREAM_RC (arena UAF / abort?) -- $DREAM_OUT"
elif [ "$OTP_RC" -ne 0 ]; then
  note_fail "GC churn: reference OTP exited rc=$OTP_RC -- $OTP_OUT"
elif [ -z "$DREAM_CK" ] || [ "$DREAM_CK" != "$OTP_CK" ]; then
  note_fail "GC churn: checksum mismatch (corruption across GC). DREAM=$DREAM_OUT OTP=$OTP_OUT"
elif [ -z "$DREAM_GC" ] || [ "$DREAM_GC" -le 0 ] 2>/dev/null; then
  note_fail "GC churn: GcDelta=$DREAM_GC -- no collection fired during the run"
else
  note_pass "GC churn: checksum matches OTP across $DREAM_GC collections ($DREAM_CK)"
fi
echo

# ===========================================================================
# 5. CLOSURE-ENV CHURN
#   Builds env-capturing closures, stores them in cons cells, hands them
#   across a spawn boundary (env crosses onto a child heap), invokes them,
#   and discards them. A deterministic checksum is the correctness anchor;
#   an abort or timeout catches root-set and scheduler failures under churn.
# ===========================================================================
echo "[5] closure-env churn -- soak_closure_churn:run($CLO_ROUNDS, $CLO_PER)"
echo "    ($((CLO_ROUNDS*CLO_PER)) env-capturing closures crossing spawn boundaries)"
run_dream "$FIXTURES/soak_closure_churn.beam" 'soak_closure_churn:run/2' "$CLO_ROUNDS" "$CLO_PER"
run_otp "soak_closure_churn:run($CLO_ROUNDS, $CLO_PER)"
echo "    DREAM rc=$DREAM_RC peakRSS=${DREAM_RSS_KB}kB out=$DREAM_OUT"
echo "    OTP   out=$OTP_OUT"
if [ "$DREAM_RC" -ne 0 ]; then
  note_fail "closure churn: DREAM exited rc=$DREAM_RC -- $DREAM_OUT"
elif [ "$OTP_RC" -ne 0 ]; then
  note_fail "closure churn: reference OTP exited rc=$OTP_RC -- $OTP_OUT"
elif [ "$DREAM_OUT" = "$OTP_OUT" ]; then
  note_pass "closure churn: checksum matches OTP across the churn ($DREAM_OUT)"
else
  note_fail "closure churn: checksum mismatch (corrupted env). DREAM=$DREAM_OUT OTP=$OTP_OUT"
fi
echo

# ===========================================================================
# 6. RING -- N processes in a ring, K token hops.  Heavy scheduler + mailbox
#   churn: each hop is a send + a context switch.  Exercises the wakeup /
#   park path under sustained inter-process messaging (the wakeup-loss wedge
#   area -- a lost wakeup would hang the ring instead of returning the hop
#   count, so a non-zero rc / hang is the wedge signal; the hop count is the
#   correctness anchor vs OTP).
# ===========================================================================
echo "[6] ring -- ring:run($RING_N, $RING_K)"
echo "    ($RING_N-proc ring, $RING_K token hops -- scheduler + wakeup churn)"
run_dream "$FIXTURES/ring.beam" 'ring:run/2' "$RING_N" "$RING_K"
run_otp "ring:run($RING_N, $RING_K)"
echo "    DREAM rc=$DREAM_RC peakRSS=${DREAM_RSS_KB}kB out=$DREAM_OUT"
echo "    OTP   out=$OTP_OUT"
if [ "$DREAM_RC" -ne 0 ]; then
  note_fail "ring: DREAM exited rc=$DREAM_RC (wedge / lost wakeup hang?) -- $DREAM_OUT"
elif [ "$OTP_RC" -ne 0 ]; then
  note_fail "ring: reference OTP exited rc=$OTP_RC -- $OTP_OUT"
elif [ "$DREAM_OUT" = "$OTP_OUT" ]; then
  note_pass "ring: hop count matches OTP, no wedge ($DREAM_OUT)"
else
  note_fail "ring: hop count mismatch vs OTP. DREAM=$DREAM_OUT OTP=$OTP_OUT"
fi
echo

# ===========================================================================
# 7. SPAWN LEAK LADDER -- per-process RSS slope across an increasing burst.
#   A flat per-process marginal across the ladder = reclaiming correctly; a
#   growing marginal = leak.  We measure peak RSS holding N idle processes
#   (spawn_idle), then the marginal kB/proc; the ladder should be ~constant.
# ===========================================================================
echo "[7] spawn leak ladder -- spawn_idle peak RSS marginal across ladder"
BASE_RSS=0
run_dream "$FIXTURES/spawn_idle.beam" 'spawn_idle:run/2' 0 1500
BASE_RSS=$DREAM_RSS_KB
echo "    N=0 baseline peakRSS=${BASE_RSS}kB"
LEAK_FAIL=0
PREV_MARG=""
for N in $LADDER; do
  run_dream "$FIXTURES/spawn_idle.beam" 'spawn_idle:run/2' "$N" 1500
  if [ "$DREAM_RC" -ne 0 ]; then
    note_fail "leak ladder: spawn_idle N=$N exited rc=$DREAM_RC -- $DREAM_OUT"
    LEAK_FAIL=1; break
  fi
  MARG=$(awk -v r="$DREAM_RSS_KB" -v b="$BASE_RSS" -v n="$N" 'BEGIN{printf "%.2f",(r-b)/n}')
  echo "    N=$N peakRSS=${DREAM_RSS_KB}kB  marginal=${MARG}kB/proc"
  if [ -n "$PREV_MARG" ]; then
    # Flag if the marginal grew by >50% step-to-step (super-linear = leak).
    GROWN=$(awk -v c="$MARG" -v p="$PREV_MARG" 'BEGIN{print (p>0 && c>1.5*p)?1:0}')
    if [ "$GROWN" = 1 ]; then
      note_fail "leak ladder: per-proc marginal jumped ${PREV_MARG}->${MARG} kB/proc (super-linear; possible leak)"
      LEAK_FAIL=1
    fi
  fi
  PREV_MARG=$MARG
done
[ "$LEAK_FAIL" = 0 ] && note_pass "spawn leak ladder: per-proc marginal stable across ladder (no leak signal)"
echo

# ===========================================================================
# Verdict.
# ===========================================================================
echo "soak: SUMMARY -- $PASS passed, $FAIL failed"
if [ "$FAIL" -eq 0 ]; then
  echo "soak: VERDICT -- CLEAN. Runtime stable under sustained churn; correctness matches OTP."
  exit 0
else
  echo "soak: VERDICT -- $FAIL DEFECT(S) surfaced. See FAIL lines above for repros." >&2
  exit 2
fi
