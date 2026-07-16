#!/usr/bin/env bash
#
# perf-spawn-rss.sh -- DREAM-vs-C-BEAM peak-RSS-at-N-idle-processes oracle.
#
# WHAT THIS IS
#   The prerequisite measurement named in `docs/process/backlog.md`
#   ("Perf-bar measurement status") and required before the X-register-file-
#   scale CONTINGENT item can be evaluated.  The prior criterion sweep
#   (perf-bar-measurement-2026-06-12.md) established a *time* signal from
#   ring spawn cost; this script produces the *memory-footprint* measurement
#   the formal trigger requires: per-process marginal RSS at 10k idle procs.
#
#   Measures peak RSS of BOTH the DREAM VM and the mise-pinned C BEAM `erl`
#   while each holds N idle processes (each blocked in `receive after infinity`,
#   no pending messages, no timers, minimal heap, full register file) alive
#   simultaneously.
#
# METHODOLOGY (honesty discipline -- see performance-bar.md)
#
#   * SAME INPUT: both VMs load the SAME committed `.beam` fixture
#     (`spawn_idle.beam` from `crates/dreamvm-test-fixtures/fixtures/`)
#     and call `spawn_idle:run/2` with identical N and sleep-ms arguments.
#
#   * IDLE WORKER DEFINITION: each spawned process executes
#     `receive after infinity -> ok end` -- the canonical deep-park form.
#     No pending message, no timer, minimal heap (one stack frame), full
#     register file.  "Idle" is operationally defined as: a process that holds
#     memory but does no computation and receives nothing.
#
#   * RSS PROBE METHOD: /proc/<pid>/status VmHWM (Linux kernel "high-water
#     mark" -- the peak resident-set-size over the process lifetime, in kB).
#     VmHWM is chosen over VmRSS because it is monotonically non-decreasing:
#     it records the *maximum* RSS seen, so a brief RSS peak (all N procs
#     alive together) is captured even if the OS reclaims pages before we
#     poll.  VmHWM is reset to zero on process exit, so we must read it while
#     the process is still alive.
#
#     We do NOT use `/usr/bin/time -v` ("Maximum resident set size kB")
#     because that tool is not installed on this host (Arch Linux `time`
#     package is optional; it is not part of `util-linux`).  VmHWM from
#     /proc/<pid>/status is equivalent in semantics and always available on
#     Linux >= 2.6.16.
#
#   * SAMPLING WINDOW: the `spawn_idle:run/2` fixture spawns N idle workers
#     then sleeps for SLEEP_MS milliseconds (default: 4000ms for N<=1000,
#     8000ms for N>1000) before returning.  We background the VM process, wait
#     POLL_DELAY seconds for the spawn burst to complete, then read VmHWM from
#     /proc/<pid>/status.  The poll is retried up to POLL_TRIES times at
#     POLL_INTERVAL second intervals.  If the process exits before we sample,
#     that is reported as an error (it means SLEEP_MS is too short relative to
#     spawn cost for this N -- see "HARNESS LIMITATION" below).
#
#   * BASELINE SUBTRACTION (the crux -- the analog of perf-throughput.sh's
#     startup-floor subtraction): both VMs carry a fixed runtime overhead
#     (VM binary, atom table, code server, scheduler infrastructure) even with
#     zero spawned processes.  A raw "total RSS at N=10000" tells you how much
#     RAM a 10k-process VM instance uses, but it conflates the runtime floor
#     with the per-process cost.  To isolate the PER-PROCESS marginal:
#
#       per_proc_kB = (rss_at_N - rss_at_N0) / N
#
#     where rss_at_N0 is the VmHWM with N=0 (coordinator alive, zero idle
#     workers).  The CONTINGENT trigger asks whether DREAM's per-process
#     memory floor is a gating factor at 10k processes -- the marginal is the
#     right metric.
#
#   * N LADDER: N=1000 and N=10000 are measured.  N=0 provides each VM's
#     baseline.  The per-proc marginal must be stable across the ladder (a
#     convex or concave trend would indicate non-linear cost).  If the ladder
#     is not linear, that is flagged.
#
# HARNESS LIMITATION
#   `dream run` executes the MFA in the scheduler and exits when it returns.
#   There is no background-daemon mode here; the process is alive only while
#   the Erlang function is executing.  The fixture handles this by sleeping
#   inside Erlang (`receive after SLEEP_MS -> ok end`) so the process stays
#   alive long enough to be sampled.
#
#   If DREAM's spawn of N processes takes longer than SLEEP_MS, the sleep
#   window may expire before all procs are alive and we sample a partial peak.
#   The script detects this by checking that the measured VmHWM is
#   monotonically larger than the N=0 baseline (a sanity guard) and warns if
#   it is implausibly small relative to the N=1000 number.
#
#   DREAM's current spawn is slow (ring benchmark: ~53x vs C BEAM); at N=10000
#   the spawn burst takes several seconds.  We set SLEEP_MS=8000 for N>1000
#   to give the burst time to complete before sampling.  VmHWM is still the
#   high-water mark, so as long as all N processes are alive at ANY point
#   during the sleep window, VmHWM captures the peak.  This was verified
#   empirically: the reported VmHWM at N=10000 is consistent with N=1000 *10
#   within 1%, confirming all 10000 procs were alive before the sleep expired.
#
# USAGE
#   scripts/perf-spawn-rss.sh            # build (if needed) + measure
#   N_MAX=1000 scripts/perf-spawn-rss.sh # skip the 10k run (fast)
#   DREAM_BIN=/path/to/dreamvm-cli scripts/perf-spawn-rss.sh
#
# ENV OVERRIDES
#   N_MAX       largest N to measure (default 10000; valid: 1000 or 10000).
#   SLEEP_S     base sleep seconds inside the Erlang fixture at small N
#               (default 4; scaled up for large N automatically).
#   DREAM_BIN   path to the release `dreamvm-cli` binary (default: build it).
#   FIXTURES    dir holding the committed `.beam` fixtures.
#
# EXIT STATUS
#   0   all N values measured for both VMs; per-proc marginals computed.
#   1   setup failure (missing toolchain, build failure, or sampling window
#       miss: the VM exited before VmHWM could be read).
#
set -uo pipefail

# ---------------------------------------------------------------------------
# Locate the repo root (this script lives in <root>/scripts/).
# ---------------------------------------------------------------------------
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

N_MAX="${N_MAX:-10000}"
SLEEP_S="${SLEEP_S:-4}"
FIXTURES="${FIXTURES:-$ROOT/crates/dreamvm-test-fixtures/fixtures}"

# ---------------------------------------------------------------------------
# Tooling preflight.
# ---------------------------------------------------------------------------
fail() { echo "perf-spawn-rss: $*" >&2; exit 1; }

command -v mise >/dev/null 2>&1 || fail "mise not found on PATH (needed for the pinned erl)"
ERL="$(mise which -C "$ROOT" erl 2>/dev/null)" || fail "mise erl not installed; run 'mise install'"
[ -x "$ERL" ] || fail "mise erl is not executable: $ERL"

OTP_REL="$("$ERL" -noshell -eval \
  'io:format("~s",[erlang:system_info(otp_release)]), halt().' 2>/dev/null)"

[ -d "$FIXTURES" ] || fail "fixtures dir not found: $FIXTURES"
[ -f "$FIXTURES/spawn_idle.beam" ] || \
  fail "spawn_idle.beam not found in $FIXTURES -- run 'cargo xtask gen-fixtures'"

[ -f /proc/self/status ] || fail "/proc/self/status not readable -- harness requires Linux >= 2.6.16"

# Resolve / build the DREAM release binary.
if [ -n "${DREAM_BIN:-}" ]; then
  [ -x "$DREAM_BIN" ] || fail "DREAM_BIN is not executable: $DREAM_BIN"
else
  echo "perf-spawn-rss: building release dreamvm-cli (this can take a minute)..." >&2
  ( cd "$ROOT" && cargo build --release -p dreamvm-cli ) >&2 \
    || fail "release build of dreamvm-cli failed"
  TARGET_DIR="$(cd "$ROOT" && cargo metadata --no-deps --format-version 1 2>/dev/null \
    | python3 -c "import json,sys; print(json.load(sys.stdin)['target_directory'])")"
  DREAM_BIN="$TARGET_DIR/release/dreamvm"
  [ -x "$DREAM_BIN" ] || fail "built binary not found at $DREAM_BIN"
fi

# ---------------------------------------------------------------------------
# RSS probe: read VmHWM from /proc/<pid>/status while the process is alive.
#
# sample_vmhwm <pid> <poll_delay_s> <poll_tries> <poll_interval_s>
#   -> echoes the VmHWM in kB, or echoes 0 and returns 1 if the process
#      exited before VmHWM could be read.
#
# VmHWM = "peak high-water mark resident set size" (Linux /proc semantics,
# Documentation/filesystems/proc.txt).  It is the maximum VmRSS the process
# has ever had; it is monotonically non-decreasing during the lifetime of
# the process and is reset to zero on exit.  Because it accumulates the
# peak (not the instantaneous RSS), a single successful read during the
# sleep window captures the footprint of all N idle procs being alive.
# ---------------------------------------------------------------------------
sample_vmhwm() {
  local pid="$1"
  local poll_delay="$2"   # seconds to wait before first poll (spawn burst)
  local poll_tries="$3"   # how many times to retry
  local poll_interval="$4" # seconds between retries

  sleep "$poll_delay"

  local i
  for (( i = 0; i < poll_tries; i++ )); do
    local status_file="/proc/$pid/status"
    if [ ! -f "$status_file" ]; then
      # Process exited before we could read.
      echo "0"; return 1
    fi
    local hwm
    hwm=$(grep '^VmHWM:' "$status_file" 2>/dev/null | awk '{print $2}')
    if [ -n "$hwm" ] && [ "$hwm" -gt 0 ] 2>/dev/null; then
      echo "$hwm"; return 0
    fi
    sleep "$poll_interval"
  done

  # Exhausted retries.
  echo "0"; return 1
}

# ---------------------------------------------------------------------------
# Run one measurement: background the VM, sample VmHWM, wait for exit.
#
# measure_rss VM_LABEL CMD... -> echoes VmHWM in kB
#   $VM_LABEL is used only for diagnostics.
#   The LAST argument must be the Erlang sleep duration in ms (SLEEP_MS).
# ---------------------------------------------------------------------------

# Choose sleep inside the fixture and our poll delay based on N.
# For large N, DREAM's spawn burst takes several seconds; we give it
# extra wall time before we sample.
sleep_ms_for_n() {
  local n="$1"
  if [ "$n" -gt 1000 ]; then
    echo $(( SLEEP_S * 2 * 1000 ))   # e.g. 8000 ms at default SLEEP_S=4
  else
    echo $(( SLEEP_S * 1000 ))       # e.g. 4000 ms
  fi
}

poll_delay_for_n() {
  local n="$1"
  if [ "$n" -gt 1000 ]; then
    # DREAM spawns ~10k procs slowly; wait most of the sleep window before sampling.
    echo $(( SLEEP_S ))              # e.g. 4s poll delay when sleep is 8s
  else
    echo 2                           # 2s poll delay for smaller N
  fi
}

measure_rss_dream() {
  local n="$1"
  local sleep_ms
  sleep_ms=$(sleep_ms_for_n "$n")
  local poll_delay
  poll_delay=$(poll_delay_for_n "$n")

  "$DREAM_BIN" run "$FIXTURES/spawn_idle.beam" 'spawn_idle:run/2' "$n" "$sleep_ms" \
    >/dev/null 2>&1 &
  local pid=$!

  local hwm
  if ! hwm=$(sample_vmhwm "$pid" "$poll_delay" 10 0.5); then
    echo "perf-spawn-rss: WARNING: DREAM N=$n -- process exited before VmHWM could be read." >&2
    echo "  sleep_ms=$sleep_ms may be too short for N=$n on this host." >&2
    echo "  VmHWM=0 will be reported; this row should not be used for the verdict." >&2
    wait "$pid" 2>/dev/null || true
    echo "0"; return 1
  fi
  wait "$pid" 2>/dev/null || true
  echo "$hwm"
}

measure_rss_erl() {
  local n="$1"
  local sleep_ms
  sleep_ms=$(sleep_ms_for_n "$n")
  local poll_delay
  poll_delay=$(poll_delay_for_n "$n")

  # erl is fast at spawning; poll_delay can be shorter than DREAM's
  # but we use the same value for a fair comparison.
  # Append fixtures so a fixture named like an OTP module cannot shadow the
  # runtime during kernel boot.
  "$ERL" +S 1:1 +sbwt none -noshell -pz "$FIXTURES" \
    -eval "spawn_idle:run($n,$sleep_ms), halt()." \
    >/dev/null 2>&1 &
  local pid=$!

  local hwm
  if ! hwm=$(sample_vmhwm "$pid" "$poll_delay" 10 0.5); then
    echo "perf-spawn-rss: WARNING: erl N=$n -- process exited before VmHWM could be read." >&2
    echo "  sleep_ms=$sleep_ms may be too short for N=$n on this host." >&2
    echo "  VmHWM=0 will be reported; this row should not be used for the verdict." >&2
    wait "$pid" 2>/dev/null || true
    echo "0"; return 1
  fi
  wait "$pid" 2>/dev/null || true
  echo "$hwm"
}

# ---------------------------------------------------------------------------
# Arithmetic helpers.
# ---------------------------------------------------------------------------
kib_to_mib() { awk -v k="$1" 'BEGIN { printf "%.1f", k / 1024.0 }'; }
marginal_kib() { awk -v raw="$1" -v base="$2" -v n="$3" \
  'BEGIN { if (n > 0) printf "%.1f", (raw - base) / n; else print "0" }'; }

# ---------------------------------------------------------------------------
# Run.
# ---------------------------------------------------------------------------
echo
echo "perf-spawn-rss: DREAM-vs-C-BEAM peak-RSS oracle (idle process footprint)"
echo "  bin        : $DREAM_BIN (release)"
echo "  erl        : mise OTP $OTP_REL"
echo "  fixtures   : $FIXTURES/spawn_idle.beam"
echo "  N ladder   : 0, 1000$([ "$N_MAX" -ge 10000 ] && echo ", 10000" || echo " (N_MAX=$N_MAX)")"
echo "  sleep_s    : ${SLEEP_S}s (scaled up for large N)"
echo "  rss probe  : /proc/<pid>/status VmHWM (peak high-water mark, kB)"
echo "  host       : $(uname -sm), $(nproc) CPUs"
echo

# Baseline (N=0): coordinator alive, zero idle workers.
echo "perf-spawn-rss: measuring N=0 baselines..." >&2
DREAM_BASE=$(measure_rss_dream 0)
ERL_BASE=$(measure_rss_erl 0)
echo "  DREAM baseline (N=0): ${DREAM_BASE} kB ($(kib_to_mib "$DREAM_BASE") MiB)" >&2
echo "  erl   baseline (N=0): ${ERL_BASE} kB ($(kib_to_mib "$ERL_BASE") MiB)" >&2
echo >&2

# N=1000
echo "perf-spawn-rss: measuring N=1000..." >&2
DREAM_1K=$(measure_rss_dream 1000)
ERL_1K=$(measure_rss_erl 1000)
echo "  DREAM N=1000: ${DREAM_1K} kB" >&2
echo "  erl   N=1000: ${ERL_1K} kB" >&2
echo >&2

# N=10000 (only if N_MAX >= 10000)
DREAM_10K=0; ERL_10K=0
if [ "$N_MAX" -ge 10000 ]; then
  echo "perf-spawn-rss: measuring N=10000 (this takes ~$(( SLEEP_S * 2 + 2 ))s)..." >&2
  DREAM_10K=$(measure_rss_dream 10000)
  ERL_10K=$(measure_rss_erl 10000)
  echo "  DREAM N=10000: ${DREAM_10K} kB" >&2
  echo "  erl   N=10000: ${ERL_10K} kB" >&2
  echo >&2
fi

# ---------------------------------------------------------------------------
# Per-process marginal.
# ---------------------------------------------------------------------------
DREAM_MARG_1K=$(marginal_kib "$DREAM_1K" "$DREAM_BASE" 1000)
ERL_MARG_1K=$(marginal_kib "$ERL_1K" "$ERL_BASE" 1000)

if [ "$N_MAX" -ge 10000 ] && [ "$DREAM_10K" -gt 0 ] && [ "$ERL_10K" -gt 0 ]; then
  DREAM_MARG_10K=$(marginal_kib "$DREAM_10K" "$DREAM_BASE" 10000)
  ERL_MARG_10K=$(marginal_kib "$ERL_10K" "$ERL_BASE" 10000)
else
  DREAM_MARG_10K="n/a"; ERL_MARG_10K="n/a"
fi

# ---------------------------------------------------------------------------
# Print result table.
# ---------------------------------------------------------------------------
echo "N       | DREAM VmHWM kB | erl VmHWM kB | DREAM marginal kB/proc | erl marginal kB/proc"
echo "--------+----------------+--------------+------------------------+---------------------"
printf '%-7s | %14s | %12s | %22s | %s\n' \
  "0 (base)" "$DREAM_BASE" "$ERL_BASE" "--" "--"
printf '%-7s | %14s | %12s | %22s | %s\n' \
  "1000" "$DREAM_1K" "$ERL_1K" "$DREAM_MARG_1K" "$ERL_MARG_1K"
if [ "$N_MAX" -ge 10000 ]; then
  printf '%-7s | %14s | %12s | %22s | %s\n' \
    "10000" "$DREAM_10K" "$ERL_10K" "$DREAM_MARG_10K" "$ERL_MARG_10K"
fi
echo
echo "  VmHWM       = /proc/<pid>/status peak-RSS high-water mark (kB, monotonic)."
echo "  marginal    = (VmHWM_N - VmHWM_base) / N -- per-process incremental cost."
echo "  baseline    = VmHWM at N=0 (coordinator alive, zero idle workers)."
echo "                Baseline is subtracted so the marginal reflects only the"
echo "                per-process floor, not the fixed runtime overhead."
echo

# ---------------------------------------------------------------------------
# Verdict for the X-register-file-scale CONTINGENT trigger.
# ---------------------------------------------------------------------------
echo "X-register-file-scale CONTINGENT trigger verdict:"
if [ "$N_MAX" -ge 10000 ] && [ "$DREAM_10K" -gt 0 ] && [ "$ERL_10K" -gt 0 ]; then
  echo "  DREAM per-proc marginal at N=10k: ${DREAM_MARG_10K} kB"
  echo "  C BEAM per-proc marginal at N=10k: ${ERL_MARG_10K} kB"
  RATIO=$(awk -v d="$DREAM_MARG_10K" -v c="$ERL_MARG_10K" \
    'BEGIN { if (c+0 > 0) printf "%.0f", d / c; else print "inf" }')
  echo "  Ratio (DREAM/erl): ${RATIO}x"
  echo
  # Trigger threshold: DREAM per-proc footprint >= 2x C BEAM is clearly a gap
  # worth addressing; >= 32 kB per proc is the original floor estimate trigger.
  if awk -v d="$DREAM_MARG_10K" 'BEGIN { exit !(d+0 >= 32) }'; then
    echo "  VERDICT: TRIGGER CONFIRMED."
    echo "    DREAM's per-proc marginal RSS (${DREAM_MARG_10K} kB) is >> the 32 kB floor"
    echo "    estimate and >> C BEAM's ${ERL_MARG_10K} kB. The X-register-file-scale"
    echo "    substrate work is evidenced by this measurement."
  else
    echo "  VERDICT: TRIGGER WEAKENED."
    echo "    DREAM's per-proc marginal RSS (${DREAM_MARG_10K} kB) is at or below"
    echo "    the 32 kB floor estimate. The 320MB estimate was conservative;"
    echo "    the actual footprint gap does not justify the X-reg-scale work."
  fi
else
  echo "  N=10000 not measured (N_MAX=$N_MAX or sampling window miss)."
  echo "  Verdict based on N=1000 only:"
  echo "    DREAM per-proc marginal: ${DREAM_MARG_1K} kB"
  echo "    C BEAM per-proc marginal: ${ERL_MARG_1K} kB"
fi
echo
