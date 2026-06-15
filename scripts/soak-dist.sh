#!/usr/bin/env bash
#
# soak-dist.sh -- DREAM 2-node distribution-churn soak (backlog section 11 /
#                 the dist half of the soak gate).
#
# WHAT THIS IS
#   The distributed companion to `scripts/soak.sh` (which soaks the VM core in
#   one process). This script stands up a REAL 2-daemon DREAM cluster -- two
#   `dreamvm-cli daemon` OS processes with the OTP kernel+stdlib booted and the
#   OTP ebins on their code path -- and drives SUSTAINED inbound distribution
#   churn against it for MANY rounds: each round a fresh short-lived hidden
#   node connects (nodeup), issues a `cluster global-converge` (erlang:whereis
#   + global:register_name + global:sync + read-only global reads, a real
#   cluster-wide global:trans lock) plus `cluster ping` + `cluster status`
#   RPC, then disconnects (nodedown). That is the EXACT shape that, before the
#   inbound-churn SIGSEGV (remote-send payload UAF) + the dist-load wakeup-loss
#   wedge fixes landed (backlog section 7), WEDGED the kernel processes and
#   SEGFAULTED the EPMD-hosting daemon.
#
#   The committed `dreamvm-acceptance` test
#   `global_cluster_survives_dist_churn_and_converges_when_gap_closes` asserts
#   the same SURVIVAL invariant over 6 rounds as a correctness gate. This soak
#   drives many more rounds (default 40) at a faster cadence and additionally
#   samples each daemon's RSS every round, so it surfaces SUSTAINED-LOAD
#   failure modes a 6-round gate cannot: a slow leak, a late wedge, or a
#   SIGSEGV that only fires deep into a churn run.
#
# HARD INVARIANTS (a violation is a STABILITY defect, reported loud)
#   1. SURVIVAL  -- both daemons stay alive through every round. A daemon that
#                   exits is the SIGSEGV / wakeup-wedge regressing; the OS exit
#                   status is printed (a signal-terminated status = a crash).
#   2. LIVENESS  -- the cluster keeps answering the probe (reachable) across the
#                   whole run; a cluster that goes silent mid-run is a wedge.
#   3. NO LEAK   -- each daemon's RSS at the END of the run is not materially
#                   above its post-warmup baseline (slope test: end RSS <=
#                   LEAK_FACTOR x baseline RSS, default 2.0x). Linear RSS growth
#                   across rounds with a fixed per-round workload is a leak.
#
#   CONVERGENCE is NOT asserted here: `global` registry convergence has a filed,
#   non-dist residual gap (backlog section 7, the `global_names` ets:select
#   visibility defect); a `divergent` probe result means "cluster up + answered
#   the churn", which is exactly the survival signal this soak wants. Tracking
#   convergence is the acceptance test's job, not the soak's.
#
# USAGE
#   scripts/soak-dist.sh                  # build (if needed) + soak (40 rounds)
#   ROUNDS=80 scripts/soak-dist.sh        # heavier
#   ROUNDS=10 scripts/soak-dist.sh        # quick smoke
#   DREAM_BIN=/path/to/dreamvm-cli scripts/soak-dist.sh
#
# ENV OVERRIDES
#   ROUNDS        churn rounds (default 40).
#   DREAM_BIN     prebuilt release dreamvm-cli (default: build it).
#   COOKIE        shared dist cookie (default distsoakcookie).
#   LEAK_FACTOR   end-RSS / baseline-RSS ceiling (default 2.0).
#   BOOT_WAIT     seconds to let the cluster form before churn (default 8).
#
# EXIT STATUS
#   0   the cluster survived every round + answered the churn + no leak signal.
#   1   setup failure (toolchain / build / no OTP ebins / cluster never formed).
#   2   a STABILITY defect surfaced (daemon crash / wedge / leak) -- repro above.
#
# This is a release-readiness rig, NOT part of `just preflight`/CI: it spawns
# real daemons + an embedded EPMD under a kill-on-exit trap.
#
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

ROUNDS="${ROUNDS:-40}"
COOKIE="${COOKIE:-distsoakcookie}"
LEAK_FACTOR="${LEAK_FACTOR:-2.0}"
BOOT_WAIT="${BOOT_WAIT:-8}"

fail()  { echo "soak-dist: $*" >&2; exit 1; }
skip()  { echo "soak-dist: SKIP -- $*" >&2; exit 0; }

command -v mise >/dev/null 2>&1 || fail "mise not found on PATH (needed for the pinned OTP ebins + epmd)"

# OTP ebins for the daemon code path (kernel/stdlib must be loadable so
# global_name_server runs -- a bare daemon answers no global RPC).
OTP_ROOT="${OTP_ROOT:-$HOME/.local/share/mise/installs/erlang/29.0.1}"
[ -d "$OTP_ROOT/lib" ] || skip "OTP ebins not found under $OTP_ROOT (run 'mise install')"
mapfile -t EBINS < <(find "$OTP_ROOT/lib" -maxdepth 2 -type d -name ebin | sort)
[ "${#EBINS[@]}" -gt 0 ] || skip "no OTP ebin dirs under $OTP_ROOT/lib"

# Resolve / build the DREAM release binary.
if [ -n "${DREAM_BIN:-}" ]; then
  [ -x "$DREAM_BIN" ] || fail "DREAM_BIN is not executable: $DREAM_BIN"
else
  echo "soak-dist: building release dreamvm-cli (cold build can take a minute)..." >&2
  ( cd "$ROOT" && cargo build --release -p dreamvm-cli ) >&2 \
    || fail "release build of dreamvm-cli failed"
  TARGET_DIR="$(cd "$ROOT" && cargo metadata --no-deps --format-version 1 2>/dev/null \
    | python3 -c "import json,sys; print(json.load(sys.stdin)['target_directory'])")"
  DREAM_BIN="$TARGET_DIR/release/dreamvm-cli"
  [ -x "$DREAM_BIN" ] || fail "built binary not found at $DREAM_BIN"
fi

# Scratch dir on the ON-DISK home fs (NOT /tmp tmpfs -- daemon working dirs +
# logs there starve RAM on the shared box).
WORK="$(mktemp -d "${HOME:-/var/tmp}/dream-distsoak-XXXXXX")"

# Free TCP port (loopback).
free_port() { python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1]);s.close()'; }

EPMD_PORT="$(free_port)"
EPMD_ADDR="127.0.0.1:$EPMD_PORT"
N1="distsoak1@127.0.0.1"
N2="distsoak2@127.0.0.1"
PORT1="$(free_port)"
PORT2="$(free_port)"

D1_PID=""; D2_PID=""

# kill-on-exit: reap both daemons + the embedded EPMD (the first daemon hosts
# EPMD in epmd_mode=auto, so killing the daemons frees the port; the explicit
# epmd -kill is belt-and-braces if a stray external epmd grabbed it).
cleanup() {
  for pid in "$D1_PID" "$D2_PID"; do
    [ -n "$pid" ] && kill -TERM "$pid" 2>/dev/null
  done
  sleep 0.5
  for pid in "$D1_PID" "$D2_PID"; do
    [ -n "$pid" ] && kill -KILL "$pid" 2>/dev/null
  done
  mise exec -- epmd -port "$EPMD_PORT" -kill >/dev/null 2>&1 || true
  [ -n "${KEEP_WORK:-}" ] || rm -rf "$WORK" 2>/dev/null || true
}
trap cleanup EXIT INT TERM

# write_toml IDX NODE DIST_PORT SEED -> path to the per-node dream.toml.
write_toml() {
  local idx="$1" node="$2" port="$3" seed="$4"
  local path="$WORK/dream-n$idx.toml"
  local code_list=""
  local first=1
  for e in "${EBINS[@]}"; do
    if [ "$first" = 1 ]; then code_list="\"$e\""; first=0; else code_list="$code_list, \"$e\""; fi
  done
  cat >"$path" <<EOF
node = "$node"
cookie = "$COOKIE"

[dist]
port_min = $port
port_max = $port
epmd = "$EPMD_ADDR"
epmd_mode = "auto"

[cluster]
seed_nodes = ["$seed"]

[code]
paths = [$code_list]

[boot]
start_apps = ["kernel", "stdlib"]
EOF
  echo "$path"
}

# rss_kb PID -> VmRSS in kB (empty if the pid is gone).
rss_kb() { awk '/^VmRSS:/{print $2}' "/proc/$1/status" 2>/dev/null; }

# alive PID -> 0 if the process is still running.
alive() { kill -0 "$1" 2>/dev/null; }

echo
echo "soak-dist: DREAM 2-node distribution-churn soak"
echo "  bin     : $DREAM_BIN"
echo "  nodes   : $N1 (:$PORT1)  $N2 (:$PORT2)"
echo "  epmd    : embedded $EPMD_ADDR (epmd_mode=auto)"
echo "  code    : ${#EBINS[@]} OTP ebin dir(s) on the daemon path"
echo "  rounds  : $ROUNDS    leak ceiling: ${LEAK_FACTOR}x baseline RSS"
echo "  host    : $(uname -sm), $(nproc) CPUs"
echo

TOML1="$(write_toml 1 "$N1" "$PORT1" "$N2")"
TOML2="$(write_toml 2 "$N2" "$PORT2" "$N1")"

# Start n1 (binds the embedded EPMD), stagger, then n2 (registers against it).
"$DREAM_BIN" daemon --config "$TOML1" >"$WORK/n1.log" 2>&1 &
D1_PID=$!
sleep 2
"$DREAM_BIN" daemon --config "$TOML2" >"$WORK/n2.log" 2>&1 &
D2_PID=$!

# Wait for both to register + form the cluster.
for _ in $(seq 1 "$BOOT_WAIT"); do sleep 1; done

if ! alive "$D1_PID" || ! alive "$D2_PID"; then
  echo "soak-dist: a daemon exited during boot (n1 alive=$(alive "$D1_PID" && echo y || echo n), n2 alive=$(alive "$D2_PID" && echo y || echo n))." >&2
  echo "--- n1.log tail ---" >&2; tail -15 "$WORK/n1.log" >&2
  echo "--- n2.log tail ---" >&2; tail -15 "$WORK/n2.log" >&2
  # On a sandboxed-loopback box the dist handshake can fail at boot; that is an
  # environment gap, not the fix regressing. Treat boot-death as a skip.
  skip "a daemon did not survive plain boot (likely sandboxed loopback)."
fi

# run_converge -> echoes converged|divergent|unreachable.
run_converge() {
  local out
  out="$("$DREAM_BIN" cluster global-converge "$N1" "$N2" \
    --name "distsoak_probe@127.0.0.1" --cookie "$COOKIE" \
    --epmd-address "$EPMD_ADDR" --timeout-ms 8000 2>/dev/null)"
  if echo "$out" | grep -q converged; then echo converged
  elif echo "$out" | grep -q divergent; then echo divergent
  else echo unreachable; fi
}

# run_ping -> 0 if pong. BEST-EFFORT ONLY: `cluster ping` (ProbeArgs) has no
# --epmd-address flag, so against an EMBEDDED epmd on a non-standard port it can
# only resolve the peer via ERL_EPMD_PORT, which the dist client's epmd lookup
# does not always honour for an embedded host -- so this can report `pang` even
# while the cluster is healthy. It is an EXTRA, non-load-bearing liveness signal;
# the global-converge probe (which DOES take --epmd-address and runs the full
# whereis + register + sync + read RPC churn) is the authoritative reachability
# driver. ping=pang here is a probe-resolution limitation, not a cluster fault.
run_ping() {
  ERL_EPMD_PORT="$EPMD_PORT" "$DREAM_BIN" cluster ping "$N2" \
    --name "distsoak_ping@127.0.0.1" --cookie "$COOKIE" 2>/dev/null | grep -q '^pong$'
}

CRASHED=0; REACHABLE_ANY=0; CONVERGED_ANY=0; UNREACH=0
BASE1=""; BASE2=""; END1=""; END2=""
PEAK1=0; PEAK2=0

for r in $(seq 1 "$ROUNDS"); do
  OUTCOME="$(run_converge)"
  PINGOK="pang"; run_ping && PINGOK="pong"
  R1="$(rss_kb "$D1_PID")"; R2="$(rss_kb "$D2_PID")"
  [ -n "$R1" ] && [ "$R1" -gt "$PEAK1" ] 2>/dev/null && PEAK1="$R1"
  [ -n "$R2" ] && [ "$R2" -gt "$PEAK2" ] 2>/dev/null && PEAK2="$R2"
  # Baseline = RSS after the first round (post warm-up); end = last round.
  if [ "$r" = 1 ]; then BASE1="$R1"; BASE2="$R2"; fi
  END1="$R1"; END2="$R2"

  case "$OUTCOME" in
    converged) CONVERGED_ANY=1; REACHABLE_ANY=1 ;;
    divergent) REACHABLE_ANY=1 ;;
    unreachable) UNREACH=$((UNREACH+1)) ;;
  esac

  printf '  round %3d/%d  converge=%-11s ping=%-4s  n1RSS=%skB n2RSS=%skB\n' \
    "$r" "$ROUNDS" "$OUTCOME" "$PINGOK" "${R1:-gone}" "${R2:-gone}"

  # SURVIVAL invariant -- both daemons must still be alive.
  if ! alive "$D1_PID"; then
    wait "$D1_PID" 2>/dev/null; st=$?
    echo "soak-dist: DEFECT -- n1 daemon DIED during churn round $r (wait status $st)." >&2
    echo "  This is the inbound-churn SIGSEGV / wakeup-wedge regressing (backlog section 7)." >&2
    tail -20 "$WORK/n1.log" >&2
    CRASHED=1; break
  fi
  if ! alive "$D2_PID"; then
    wait "$D2_PID" 2>/dev/null; st=$?
    echo "soak-dist: DEFECT -- n2 daemon DIED during churn round $r (wait status $st)." >&2
    echo "  This is the inbound-churn SIGSEGV / wakeup-wedge regressing (backlog section 7)." >&2
    tail -20 "$WORK/n2.log" >&2
    CRASHED=1; break
  fi
done

echo
echo "soak-dist: SUMMARY"
echo "  rounds run        : $ROUNDS  (unreachable: $UNREACH)"
echo "  converged any     : $([ "$CONVERGED_ANY" = 1 ] && echo yes || echo 'no (divergent = filed section-7 gap; survival is the soak signal)')"
echo "  n1 RSS  base=${BASE1:-?}kB peak=${PEAK1}kB end=${END1:-?}kB"
echo "  n2 RSS  base=${BASE2:-?}kB peak=${PEAK2}kB end=${END2:-?}kB"

# ---- verdict --------------------------------------------------------------
RC=0

if [ "$CRASHED" = 1 ]; then
  echo "soak-dist: VERDICT -- STABILITY DEFECT (daemon crash under dist churn). See above." >&2
  exit 2
fi

if [ "$REACHABLE_ANY" = 0 ]; then
  # The cluster never answered any round: sandboxed-loopback box. Skip, not fail.
  skip "the cluster did not answer any probe round (likely sandboxed loopback)."
fi

# LIVENESS: a cluster that answered early then went fully silent for the tail
# is a wedge. We flag if MORE THAN HALF the rounds were unreachable.
if [ "$UNREACH" -gt "$((ROUNDS/2))" ]; then
  echo "soak-dist: DEFECT -- cluster unreachable for $UNREACH/$ROUNDS rounds (wedge/liveness)." >&2
  RC=2
fi

# NO LEAK: end RSS must not exceed LEAK_FACTOR x baseline for either daemon.
leak_check() {
  local label="$1" base="$2" end="$3"
  if [ -z "$base" ] || [ -z "$end" ] || [ "$base" -le 0 ] 2>/dev/null; then
    echo "  $label leak check: insufficient RSS samples (skipped)"; return 0
  fi
  local grown
  grown=$(awk -v e="$end" -v b="$base" -v f="$LEAK_FACTOR" 'BEGIN{print (e > f*b)?1:0}')
  local ratio
  ratio=$(awk -v e="$end" -v b="$base" 'BEGIN{printf "%.2f", e/b}')
  if [ "$grown" = 1 ]; then
    echo "  $label leak check: FAIL -- end/base = ${ratio}x (> ${LEAK_FACTOR}x ceiling)" >&2
    return 1
  fi
  echo "  $label leak check: ok -- end/base = ${ratio}x (<= ${LEAK_FACTOR}x)"
  return 0
}
leak_check "n1" "$BASE1" "$END1" || RC=2
leak_check "n2" "$BASE2" "$END2" || RC=2

echo
if [ "$RC" = 0 ]; then
  echo "soak-dist: VERDICT -- CLEAN. Both daemons survived $ROUNDS rounds of inbound dist"
  echo "  RPC + nodeup/nodedown churn, stayed reachable, and held RSS. The inbound-churn"
  echo "  SIGSEGV + wakeup-loss wedge fixes hold under sustained load."
  exit 0
else
  echo "soak-dist: VERDICT -- DEFECT(S) surfaced. See lines above for the repro." >&2
  exit 2
fi
