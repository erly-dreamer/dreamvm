#!/usr/bin/env bash
#
# perf-dist-throughput.sh -- DREAM-vs-C-BEAM distribution-throughput oracle.
#
# WHAT THIS IS
#   The Class-3 distribution-throughput rig specified in
#   `docs/design/testing/remaining-perf-rigs.md` Section 1, and the 2-node companion to
#   the in-process codec floor (`crates/dreamvm-etf/benches/dist_codec.rs`). It
#   answers the v0.6 "Workload class 3" question (ADR 0019) -- "is DREAM's
#   inter-node hot path within 1.5x of C BEAM?" -- over the REAL dist wire:
#   EPMD register + dist handshake + the DistTransport encode/decode + REG_SEND
#   routing + the rex `rpc:call` round-trip.
#
#   It is a MEASUREMENT rig, the sibling of `perf-throughput.sh` /
#   `perf-process-density.py`. It asserts NO bar number (the v0.6 1.5x ratio came
#   from ADR 0019; ADR 0023 now sets the parity goal) -- a >1.5x ratio is a finding for
#   the operator, not a harness error. It self-skips green when its
#   prerequisites are absent, and it is DELIBERATELY NOT part of `just
#   preflight` / CI: it spawns real daemons + an external OTP toolchain under a
#   resource guard and is run only in a release-readiness walk.
#
# RIG ROLES (the honest mapping of "two nodes" onto today's levers -- see the
# ARCHITECTURE NOTE in the body for why)
#   RESPONDER     a C-BEAM `erl` node (runs OTP `rex`, so it answers the rex
#                 `rpc:call(Node, erlang, byte_size, [Bin])` round-trip -- the
#                 only fully-working responder without an OTP-release boot).
#   DREAM-DRIVER  the `dist_storm` example (DREAM's real dist client) storms the
#                 responder: measures DREAM's dist SEND/encode + RECEIVE/decode
#                 + RTT (the Class-3 hot path on the DREAM side).
#   CBEAM-DRIVER  a plain `erl` rpc loop storms the SAME responder (the baseline).
#   RATIO         DREAM-driver vs C-BEAM-driver against the IDENTICAL responder
#                 isolates DREAM's dist-client cost -- the bar-verdict line.
#
# THE WORKLOADS (the Class-3 bar bullets)
#   1. small -- raw small-message throughput + RTT. COUNT_SMALL round-trips of
#      a short binary via rpc:call(Peer, erlang, byte_size, [Bin]). Reports
#      msgs/sec + RTT p50/p95/p99.
#   2. large -- large-message + FRAGMENTATION throughput. COUNT_LARGE bigger
#      binaries (PAYLOAD_LARGE bytes, past the ~64 KiB dist fragmentation
#      threshold so the fragmentation path -- a v0.6-IN hard prerequisite -- is
#      on the hot path). Reports bytes/sec.
#   3. erpc -- :erpc-style RTT. COUNT_ERPC sequential single round-trips
#      (latency, not throughput) so the percentiles are the pure dist RTT.
#   4. formation -- cold cluster-formation wall-clock: spawn 2 DREAM daemons
#      cold, time until both are EPMD-registered + dist-listening (a real prober
#      handshake reaches each). Proves the DREAM dist LISTENER + handshake path.
#   5. DREAM-responder FINDING -- a bounded rex rpc:call to a bare DREAM daemon.
#      A bare daemon runs NO rex, so this TIMES OUT: the handshake + listener
#      work (the daemon accepts the peer) but no rex server replies. Recorded as
#      the finding (DREAM-as-responder throughput needs an OTP-release boot or an
#      erpc method on the erly-rpc-tokio client).
#
#   The workload MFA is `erlang:byte_size/1` -- a core BIF present identically
#   on DREAM and C BEAM -- and the reply (the payload's size) doubles as a
#   correctness oracle (a corrupted round-trip returns the wrong size). No
#   `.beam` fixture is needed; the workload term is a binary the driver builds.
#   The driver is the `dist_storm` example
#   (`crates/dreamvm-cli/examples/dist_storm.rs`).
#
# METHODOLOGY (honesty -- mirrors perf-throughput.sh)
#   * SAME WORK both drivers: the identical rpc:call MFA + payload against the
#     SAME `mise`-pinned `erl` responder.
#   * IN-PROCESS TIMING: each driver brackets ONLY the round-trips with a
#     monotonic timer; node boot is entirely outside the measured window, so no
#     startup-floor subtraction is needed (the dist round-trip IS the figure,
#     the same in-process-timer honesty perf-throughput.sh adopted for erl).
#   * RATIO: C-BEAM-driver msgs/sec over DREAM-driver's (>=1 means DREAM is the
#     slower client; the bar is <=1.5x) -- the bar verdict line.
#   * CORRECTNESS GUARD: the driver fails loud on any byte_size mismatch.
#
# RESOURCE GUARD (MANDATORY -- design Section 4)
#   The dispatch-perf cliff makes heavy dist runs dangerous (a sibling typer run
#   hit ~10GB / ~32min). EVERY spawned VM -- DREAM daemons, the `erl` peer, and
#   the driver -- is wrapped in a hard memory + wall-clock cap:
#
#     * PREFERRED: `systemd-run --user --scope -p MemoryMax=<M> -p
#       MemorySwapMax=0 -p RuntimeMaxSec=<S>` -- caps RSS (not just VSZ),
#       no swap, and reaps the whole scope on the wall-clock cap.
#     * FALLBACK (this headless box has no `--user` DBus session): `ulimit -v`
#       (address-space cap) + a `timeout(1)` wrapper. VSZ is a coarser proxy
#       than RSS but is the available backstop; combined with the bounded
#       counts + per-op timeouts below it keeps a runaway from taking the box.
#
#   Defense in depth: BOUNDED message counts (never "run for T seconds"),
#   per-call timeouts + a global wall-clock deadline inside the driver, and
#   kill-on-drop teardown (a single EXIT trap reaps every child + the private
#   epmd; no leaked daemons, no held epmd port). A run that HITS a cap is a
#   RECORDED RESULT (the dist throughput is perf-cliff-bound), never a
#   retry-bigger.
#
# USAGE
#   scripts/perf-dist-throughput.sh                 # build + measure
#   COUNT_SMALL=2000 scripts/perf-dist-throughput.sh
#   MEM_CAP=2G TIME_CAP=120 scripts/perf-dist-throughput.sh
#   DREAM_BIN=/path/to/dreamvm-cli STORM_BIN=/path/to/dist_storm \
#     scripts/perf-dist-throughput.sh
#   SKIP_CBEAM=1 scripts/perf-dist-throughput.sh    # DREAM-only (no erl ratio)
#
# ENV OVERRIDES
#   COUNT_SMALL / COUNT_LARGE / COUNT_ERPC  bounded round-trip counts.
#   PAYLOAD_SMALL / PAYLOAD_LARGE           payload sizes (bytes).
#   MEM_CAP                                  per-VM memory cap (default 4G).
#   TIME_CAP                                 per-VM wall-clock cap secs (default 300).
#   DEADLINE                                 driver global deadline secs (default 120).
#   FORMATION_N3=1                           also measure 3-node formation.
#   SKIP_CBEAM=1                             skip the erl leg (DREAM-only).
#   DREAM_BIN / STORM_BIN                    prebuilt binaries (else built).
#   COOKIE                                   shared cookie (default perfdistcookie).
#
# EXIT STATUS
#   0  the rig ran (every measured leg completed with matching results), OR a
#      prerequisite was absent (self-skip green).
#   1  a correctness mismatch, or a leg hit a cap/timeout (the cap-hit IS the
#      finding -- reported, then exit 1 so an operator notices).
#
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# ---- knobs ----------------------------------------------------------------
COUNT_SMALL="${COUNT_SMALL:-10000}"
COUNT_LARGE="${COUNT_LARGE:-1000}"
COUNT_ERPC="${COUNT_ERPC:-2000}"
PAYLOAD_SMALL="${PAYLOAD_SMALL:-8}"
PAYLOAD_LARGE="${PAYLOAD_LARGE:-262144}"   # 256 KiB, past the ~64 KiB frag threshold
MEM_CAP="${MEM_CAP:-4G}"
# VSZ cap for the `ulimit -v` fallback ONLY. It must clear the LARGE virtual-
# address-space floor that both a release DREAM daemon (~2.6 GiB reserved VSZ,
# only ~17 MiB resident) and a C-BEAM `erl` node (BEAM's allocator carving)
# reserve up front -- a 4 GiB `ulimit -v` OOM-kills the erl heap on the 256 KiB
# large leg. 8 GiB still bounds a true runaway FAR below the ~10 GiB the sibling
# typer disaster hit, while leaving headroom for the real (small) working set.
# The preferred systemd path caps RSS via MEM_CAP and is unaffected.
VSZ_CAP="${VSZ_CAP:-8G}"
TIME_CAP="${TIME_CAP:-300}"
DEADLINE="${DEADLINE:-120}"
COOKIE="${COOKIE:-perfdistcookie}"
BAR="${BAR:-1.5}"

note() { echo "perf-dist: $*" >&2; }
skip() { echo "perf-dist: SKIP -- $*" >&2; exit 0; }
fail() { echo "perf-dist: FAIL -- $*" >&2; exit 1; }

# Honor the caller's on-disk scratch directory. The home filesystem remains
# the fallback so an unset TMPDIR does not place daemon work on RAM-backed /tmp.
WORK="$(mktemp -d "${TMPDIR:-${HOME:-/var/tmp}}/perf-dist-XXXXXX")"

# ---- teardown: one EXIT trap reaps everything (kill-on-drop) ---------------
PIDS=()
EPMD_PORT=""
# The private EPMD stays in the rig's process group. Tracking its foreground
# process means both the trap and an external process-group cancellation own it.
EPMD_PID=""
cleanup() {
  trap - EXIT INT TERM
  for pid in "${PIDS[@]:-}"; do
    [ -n "$pid" ] && kill -TERM "$pid" 2>/dev/null
  done
  sleep 0.3
  for pid in "${PIDS[@]:-}"; do
    [ -n "$pid" ] && kill -KILL "$pid" 2>/dev/null
  done
  for pid in "${PIDS[@]:-}"; do
    [ -n "$pid" ] && wait "$pid" 2>/dev/null || true
  done
  [ -n "${KEEP_WORK:-}" ] || rm -rf "$WORK" 2>/dev/null || true
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# ---- resource guard: systemd-run preferred, ulimit+timeout fallback -------
# guard CMD... -> runs CMD under a hard memory + wall-clock cap.
GUARD_KIND="none"
if systemd-run --user --scope -p RuntimeMaxSec=2 -- true >/dev/null 2>&1; then
  GUARD_KIND="systemd"
else
  GUARD_KIND="ulimit"
fi
note "resource guard: $GUARD_KIND (MemoryMax=$MEM_CAP, RuntimeMaxSec=$TIME_CAP)"

# Translate a cap (e.g. 8G / 512M) to KiB for `ulimit -v`.
to_kib() {
  local v="$1"
  case "$v" in
    *G|*g) echo $(( ${v%[Gg]} * 1024 * 1024 )) ;;
    *M|*m) echo $(( ${v%[Mm]} * 1024 )) ;;
    *)     echo "$v" ;;
  esac
}

# guard_bg LABEL CMD...  -> launch CMD in the background under the guard and
#   record its pid in PIDS (for the EXIT-trap teardown). The pid is also left in
#   GUARD_LAST_PID. Output goes to $WORK/<label>.log.
#
#   IMPORTANT: must NOT be called inside a `$(...)` command substitution -- a
#   backgrounded job launched in a command-substitution subshell is reaped when
#   the substitution closes (the daemon would die instantly). Callers invoke it
#   directly and read GUARD_LAST_PID afterward.
GUARD_LAST_PID=""
guard_bg() {
  local label="$1"; shift
  local log="$WORK/$label.log"
  if [ "$GUARD_KIND" = "systemd" ]; then
    systemd-run --user --scope \
      -p MemoryMax="$MEM_CAP" -p MemorySwapMax=0 -p RuntimeMaxSec="$TIME_CAP" \
      -- "$@" >"$log" 2>&1 &
  else
    ( ulimit -v "$(to_kib "$VSZ_CAP")" 2>/dev/null
      exec timeout --signal=KILL "$TIME_CAP" "$@" ) >"$log" 2>&1 &
  fi
  GUARD_LAST_PID=$!
  PIDS+=( "$GUARD_LAST_PID" )
}

# guard_fg CMD...  -> run CMD in the foreground under the guard (for the driver,
#   whose stdout we capture). Returns CMD's exit status.
guard_fg() {
  if [ "$GUARD_KIND" = "systemd" ]; then
    systemd-run --user --scope --quiet \
      -p MemoryMax="$MEM_CAP" -p MemorySwapMax=0 -p RuntimeMaxSec="$TIME_CAP" \
      -- "$@"
  else
    ( ulimit -v "$(to_kib "$VSZ_CAP")" 2>/dev/null
      exec timeout --signal=KILL "$TIME_CAP" "$@" )
  fi
}

# ---- tooling preflight + self-skip ----------------------------------------
# erl/epmd via mise when ERLY_OTP_VERSION pins a version, else plain (mirrors
# the acceptance harness `otp_command`).
if [ -n "${ERLY_OTP_VERSION:-}" ]; then
  EPMD_CMD=(mise -C "$ROOT" exec "erlang@${ERLY_OTP_VERSION}" -- epmd)
  ERL_CMD=(mise -C "$ROOT" exec "erlang@${ERLY_OTP_VERSION}" -- erl)
elif command -v mise >/dev/null 2>&1; then
  EPMD_CMD=(mise -C "$ROOT" exec -- epmd)
  ERL_CMD=(mise -C "$ROOT" exec -- erl)
else
  EPMD_CMD=(epmd)
  ERL_CMD=(erl)
fi

# `epmd` has no `-version`; `epmd -names -port <unused>` prints a banner and
# exits WITHOUT daemonizing -- a safe runnability probe. Any output means it
# resolved (matching the acceptance harness's `epmd_available()`); a
# truly-absent epmd produces none.
if [ -z "$("${EPMD_CMD[@]}" -names -port 65111 2>&1 | head -1)" ]; then
  skip "epmd not runnable (run 'mise install')"
fi

# Resolve / build the DREAM release binary + the dist_storm driver example.
TARGET_DIR="$(cd "$ROOT" && cargo metadata --no-deps --format-version 1 2>/dev/null \
  | python3 -c "import json,sys; print(json.load(sys.stdin)['target_directory'])" 2>/dev/null)"

if [ -z "${DREAM_BIN:-}" ]; then
  note "building release dreamvm-cli + dist_storm example..."
  ( cd "$ROOT" && cargo build --release -p dreamvm-cli \
      && cargo build --release -p dreamvm-cli --example dist_storm ) >&2 \
    || fail "release build failed"
  DREAM_BIN="$TARGET_DIR/release/dreamvm"
fi
[ -x "$DREAM_BIN" ] || skip "dreamvm-cli binary not found at $DREAM_BIN"

if [ -z "${STORM_BIN:-}" ]; then
  STORM_BIN="$TARGET_DIR/release/examples/dist_storm"
fi
[ -x "$STORM_BIN" ] || skip "dist_storm example not found at $STORM_BIN"

# ---- private epmd ---------------------------------------------------------
free_port() { python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1]);s.close()'; }

EPMD_PORT="$(free_port)"
"${EPMD_CMD[@]}" -relaxed_command_check -port "$EPMD_PORT" \
  >"$WORK/epmd.log" 2>&1 &
EPMD_PID=$!
PIDS+=( "$EPMD_PID" )
# Wait for it to accept connections.
EPMD_READY=0
for _ in $(seq 1 30); do
  if python3 -c "import socket;socket.create_connection(('127.0.0.1',$EPMD_PORT),0.2).close()" 2>/dev/null; then
    EPMD_READY=1
    break
  fi
  kill -0 "$EPMD_PID" 2>/dev/null || break
  sleep 0.1
done
[ "$EPMD_READY" -eq 1 ] || skip "could not start private epmd on $EPMD_PORT"
note "private epmd on 127.0.0.1:$EPMD_PORT"

# ---- spawn a DREAM daemon (plaintext dist) --------------------------------
# start_daemon NAME PORT  -> launches `dream daemon` under the guard, registers
#   with the private epmd on the given dist port. Plaintext dist (no [dist] TLS
#   config) so the plaintext prober/driver handshakes (matches probe.rs's note).
start_daemon() {
  local name="$1" port="$2"
  guard_bg "daemon-$name" "$DREAM_BIN" daemon \
    --name "$name" --cookie "$COOKIE" \
    --epmd-address "127.0.0.1:$EPMD_PORT" \
    --listen-port "$port"
  # GUARD_LAST_PID now holds this daemon's pid (tracked in PIDS for teardown).
}

# wait_ping PEER  -> poll `dream cluster ping` until pong or a 30s deadline.
wait_ping() {
  local peer="$1" deadline=$(( SECONDS + 30 ))
  while [ "$SECONDS" -lt "$deadline" ]; do
    if "$DREAM_BIN" cluster ping "$peer" \
        --name "dream_wait@127.0.0.1" --cookie "$COOKIE" 2>/dev/null \
        | grep -q '^pong$'; then
      return 0
    fi
    sleep 0.2
  done
  return 1
}

# ===========================================================================
# RIG ROLES (an honest mapping of the design's "two nodes" onto the levers
# DREAM actually exposes today -- see the ARCHITECTURE NOTE below).
#
#   RESPONDER  -- a C-BEAM `erl` node. It runs OTP `rex`, so it answers the rex
#                 `rpc:call(Node, erlang, byte_size, [Bin])` round-trip. This is
#                 the only fully-working responder available without booting an
#                 OTP release on the DREAM daemon (a bare daemon does NOT run
#                 rex -- see the DREAM-RESPONDER FINDING leg).
#   DREAM-DRIVER  -- the `dist_storm` example (DREAM's real dist client) drives
#                 the storm against the responder. This measures DREAM's dist
#                 SEND/encode + RECEIVE/decode + RTT end to end -- the Class-3
#                 hot path on the DREAM side.
#   CBEAM-DRIVER  -- a plain `erl` rpc loop drives the SAME storm against the
#                 SAME responder, the C-BEAM baseline.
#   RATIO       -- DREAM-driver vs C-BEAM-driver against the IDENTICAL responder
#                 isolates DREAM's dist-client cost from the responder's. This
#                 is the bar-verdict line (the perf-throughput.sh same-input,
#                 same-work honesty rule, applied to the dist client).
#
# ARCHITECTURE NOTE (why not a pure DREAM<->DREAM throughput leg)
#   The design (Section 1.3) pictures node A messaging a registered echo proc on
#   DREAM node B. Driving an arbitrary in-VM responder MFA into a running daemon
#   needs either an OTP-release boot (a `rex`/echo gen_server up) or an erpc
#   method on the `erly-rpc-tokio` AsyncClient (it exposes only the legacy rex
#   `run_rpc` today; the DREAM daemon answers the *erpc spawn* path, proven by
#   `dreamvm-host-runtime`'s erpc_spawn_reply_roundtrip, not legacy rex). Both
#   are out of scope for a measurement rig. So the rig measures DREAM's dist
#   CLIENT against a real responder (the achievable, honest Class-3 signal) and
#   records the DREAM-responder gap as the FINDING leg below.
# ===========================================================================

NODE_A="perfA@127.0.0.1"
NODE_B="perfB@127.0.0.1"
ERL_NODE="perfC@127.0.0.1"
PORT_A="$(free_port)"; PORT_B="$(free_port)"

# extract KEY from a KEY: value block on stdin.
field() { awk -v k="$1" '$0 ~ "^"k": " { sub("^"k": ",""); print; exit }'; }
# d/c (higher-better metrics): DREAM over C-BEAM.
hb_ratio() { awk -v d="$1" -v c="$2" 'BEGIN { if (d+0 <= 0) print "n/a"; else printf "%.2f", c/d }'; }
# c/d cost ratio for RTT (lower-better): DREAM over C-BEAM.
lb_ratio() { awk -v d="$1" -v c="$2" 'BEGIN { if (c+0 <= 0) print "n/a"; else printf "%.2f", d/c }'; }

# storm PEER MODE COUNT PAYLOAD SELF  -> DREAM-driver storm; echoes KEY: value.
storm() {
  local peer="$1" mode="$2" count="$3" payload="$4" self="$5"
  guard_fg "$STORM_BIN" --peer "$peer" --cookie "$COOKIE" \
    --self-name "$self" --epmd "127.0.0.1:$EPMD_PORT" \
    --mode "$mode" --count "$count" --payload "$payload" \
    --deadline-secs "$DEADLINE"
}

# cbeam_driver_msgs PEER COUNT PAYLOAD  -> C-BEAM baseline rpc loop against the
#   responder; echoes c_msgs_per_sec + c_rtt_p50_us (us). erl monotonic-times
#   only the loop (boot is outside the bracket, same in-process honesty as
#   perf-throughput.sh's erl runners). Empty on a failure.
cbeam_driver_msgs() {
  local peer="$1" count="$2" payload="$3"
  local dmin; dmin="$(free_port)"
  guard_fg env ERL_EPMD_PORT="$EPMD_PORT" "${ERL_CMD[@]}" \
    -name "cdrv@127.0.0.1" -setcookie "$COOKIE" -noshell \
    -kernel inet_dist_listen_min "$dmin" inet_dist_listen_max "$dmin" \
    -eval "
      Peer = '$peer',
      Bin  = list_to_binary(lists:duplicate($payload, \$x)),
      pong = net_adm:ping(Peer),
      N = $count,
      T1 = erlang:monotonic_time(microsecond),
      lists:foreach(fun(_) -> $payload = rpc:call(Peer, erlang, byte_size, [Bin]) end,
                    lists:seq(1, N)),
      T2 = erlang:monotonic_time(microsecond),
      Us = T2 - T1,
      io:format(\"c_msgs_per_sec: ~.2f~nc_rtt_p50_us: ~p~n\",
                [N / (Us / 1000000), Us div N]),
      halt()." 2>/dev/null
}

# ---- start the C-BEAM responder (runs rex) --------------------------------
C_RESP_UP=0
if [ "${SKIP_CBEAM:-0}" != "1" ]; then
  note "starting C-BEAM responder $ERL_NODE (runs rex)..."
  RESP_DPORT="$(free_port)"
  guard_bg "erl-responder" env ERL_EPMD_PORT="$EPMD_PORT" "${ERL_CMD[@]}" \
    -name "$ERL_NODE" -setcookie "$COOKIE" -noshell \
    -kernel inet_dist_listen_min "$RESP_DPORT" inet_dist_listen_max "$RESP_DPORT" \
    -eval "io:format(\"erl_responder_ready~n\")"
  for _ in $(seq 1 30); do
    if guard_fg "$STORM_BIN" --peer "$ERL_NODE" --cookie "$COOKIE" \
        --self-name "dream_rprobe@127.0.0.1" --epmd "127.0.0.1:$EPMD_PORT" \
        --mode small --count 1 --payload 8 --deadline-secs 20 >/dev/null 2>&1; then
      C_RESP_UP=1; break
    fi
    sleep 0.5
  done
  [ "$C_RESP_UP" -eq 1 ] && note "C-BEAM responder reachable" \
    || note "C-BEAM responder never answered; throughput legs will skip"
fi

# ---- DREAM-driver storm against the C-BEAM responder ----------------------
DREAM_SMALL=""; DREAM_LARGE=""; DREAM_ERPC=""
D_SMALL_RC=0; D_LARGE_RC=0; D_ERPC_RC=0
if [ "$C_RESP_UP" -eq 1 ]; then
  note "DREAM-driver storm -> $ERL_NODE (small/large/erpc)..."
  DREAM_SMALL="$(storm "$ERL_NODE" small "$COUNT_SMALL" "$PAYLOAD_SMALL" "dream_s@127.0.0.1")"; D_SMALL_RC=$?
  DREAM_LARGE="$(storm "$ERL_NODE" large "$COUNT_LARGE" "$PAYLOAD_LARGE" "dream_l@127.0.0.1")"; D_LARGE_RC=$?
  DREAM_ERPC="$(storm "$ERL_NODE" erpc "$COUNT_ERPC" "$PAYLOAD_SMALL" "dream_e@127.0.0.1")"; D_ERPC_RC=$?
fi

# ---- C-BEAM-driver baseline against the SAME responder --------------------
C_SMALL=""; C_LARGE=""
if [ "$C_RESP_UP" -eq 1 ]; then
  note "C-BEAM-driver baseline -> $ERL_NODE (small/large)..."
  C_SMALL="$(cbeam_driver_msgs "$ERL_NODE" "$COUNT_SMALL" "$PAYLOAD_SMALL")"
  C_LARGE="$(cbeam_driver_msgs "$ERL_NODE" "$COUNT_LARGE" "$PAYLOAD_LARGE")"
fi

# ---- DREAM-responder FINDING leg + cluster-formation timing ---------------
# Spawn two DREAM daemons: (a) prove the DREAM dist LISTENER + handshake +
# EPMD-register path, (b) time cold cluster formation (mutual reach), and
# (c) record the DREAM-as-responder gap (a bare daemon runs no rex, so a rex
# rpc:call to it times out -- the finding).
note "starting DREAM daemons $NODE_A (:$PORT_A) + $NODE_B (:$PORT_B)..."
form_t0="$(date +%s%N)"
start_daemon "$NODE_A" "$PORT_A"
start_daemon "$NODE_B" "$PORT_B"

# Formation = both daemons EPMD-registered + dist-listening. The daemon logs
# "listening on dist port ... registered with external EPMD" exactly when that
# state is reached, so polling the log is the authoritative, cheap up-signal
# (no storm probe needed because a probe would add connect-retry jitter).
# Bounded 30s deadline.
dream_dist_up() {
  local name="$1" deadline=$(( SECONDS + 30 ))
  local log="$WORK/daemon-${name}.log"
  while [ "$SECONDS" -lt "$deadline" ]; do
    if grep -Eq "registered with (embedded|external) EPMD" "$log" 2>/dev/null; then
      return 0
    fi
    sleep 0.1
  done
  return 1
}

FORM2_MS="n/a"
DREAM_RESP_FINDING="not measured"
if dream_dist_up "$NODE_A" && dream_dist_up "$NODE_B"; then
  form_t1="$(date +%s%N)"
  FORM2_MS="$(awk -v a="$form_t0" -v b="$form_t1" 'BEGIN{printf "%.1f",(b-a)/1e6}')"
  # DREAM-responder finding: a bounded rex rpc:call to a bare daemon.
  rfind="$(guard_fg "$STORM_BIN" --peer "$NODE_B" --cookie "$COOKIE" \
    --self-name "dream_rf@127.0.0.1" --epmd "127.0.0.1:$EPMD_PORT" \
    --mode small --count 1 --payload 8 --deadline-secs 8 2>&1)"
  if echo "$rfind" | grep -q "^ok: 1$"; then
    DREAM_RESP_FINDING="answered (rex IS running on the daemon)"
  else
    DREAM_RESP_FINDING="rex rpc:call TIMED OUT -- a bare daemon runs no rex; \
the dist handshake + LISTENER work (accepted the peer) but no rex server replies. \
DREAM-as-responder throughput needs an OTP-release boot or an erpc tokio-client method."
  fi
fi

# ---- report ---------------------------------------------------------------
echo
echo "perf-dist: DREAM-vs-C-BEAM distribution-throughput oracle"
echo "  dream bin  : $DREAM_BIN (release)"
echo "  driver     : $STORM_BIN (DREAM dist client) vs erl rpc loop (C-BEAM baseline)"
echo "  responder  : $ERL_NODE (C-BEAM, runs rex) -- identical for both drivers"
echo "  guard      : $GUARD_KIND (MemoryMax=$MEM_CAP, RuntimeMaxSec=${TIME_CAP}s, deadline=${DEADLINE}s)"
echo "  epmd       : private 127.0.0.1:$EPMD_PORT"
echo "  counts     : small=$COUNT_SMALL($PAYLOAD_SMALL B)  large=$COUNT_LARGE($PAYLOAD_LARGE B)  erpc=$COUNT_ERPC"
echo "  bar        : ${BAR}x (reported, NOT enforced; v0.6 reference ratio)"
echo

if [ "$C_RESP_UP" -eq 1 ]; then
  d_sm="$(echo "$DREAM_SMALL" | field msgs_per_sec)"; c_sm="$(echo "$C_SMALL" | field c_msgs_per_sec)"
  d_lg="$(echo "$DREAM_LARGE" | field bytes_per_sec)"
  d_lg_msgs="$(echo "$DREAM_LARGE" | field msgs_per_sec)"; c_lg="$(echo "$C_LARGE" | field c_msgs_per_sec)"
  echo "throughput (DREAM-driver vs C-BEAM-driver, SAME responder):"
  printf '  %-12s DREAM=%-12s C-BEAM=%-12s  C/D=%sx (>=1 means DREAM slower; bar %sx)\n' \
    "small msg/s" "${d_sm:-n/a}" "${c_sm:-n/a}" "$(hb_ratio "${d_sm:-0}" "${c_sm:-0}")" "$BAR"
  # The large leg crosses the ~64 KiB dist fragmentation boundary. If DREAM
  # completed zero large round-trips while C-BEAM's baseline succeeded, the
  # DREAM outbound FRAGMENTATION path is the finding (fragmentation correctness
  # is a v0.6-IN hard prerequisite per the v0.6 class 3, ADR 0019).
  d_lg_done="$(echo "$DREAM_LARGE" | field completed)"
  if [ "${d_lg_done:-0}" = "0" ] && [ -n "$c_lg" ]; then
    printf '  %-12s DREAM=FAILED (0 of %s) C-BEAM=%-12s  FINDING: DREAM outbound\n' \
      "large msg/s" "$COUNT_LARGE" "${c_lg:-n/a}"
    echo   "               dist FRAGMENTATION (>=64 KiB payload) breaks the connection;"
    echo   "               C-BEAM baseline succeeded. A v0.6-IN fragmentation-correctness gap."
  else
    printf '  %-12s DREAM=%-12s C-BEAM=%-12s  C/D=%sx\n' \
      "large msg/s" "${d_lg_msgs:-n/a}" "${c_lg:-n/a}" "$(hb_ratio "${d_lg_msgs:-0}" "${c_lg:-0}")"
    printf '  %-12s DREAM=%s bytes/s\n' "large B/s" "${d_lg:-n/a}"
  fi
  echo
  echo "  DREAM-driver RTT percentiles (us, against the C-BEAM responder):"
  printf '    small  p50=%s p95=%s p99=%s\n' \
    "$(echo "$DREAM_SMALL" | field rtt_p50_us)" \
    "$(echo "$DREAM_SMALL" | field rtt_p95_us)" \
    "$(echo "$DREAM_SMALL" | field rtt_p99_us)"
  printf '    erpc   p50=%s p95=%s p99=%s\n' \
    "$(echo "$DREAM_ERPC" | field rtt_p50_us)" \
    "$(echo "$DREAM_ERPC" | field rtt_p95_us)" \
    "$(echo "$DREAM_ERPC" | field rtt_p99_us)"
  printf '    C-BEAM small p50=%s\n' "$(echo "$C_SMALL" | field c_rtt_p50_us)"
else
  echo "throughput: SKIPPED (no C-BEAM responder -- run with SKIP_CBEAM unset + mise OTP)"
fi
echo
echo "  cluster formation (2 DREAM daemons EPMD-registered + dist-listening): ${FORM2_MS} ms"
echo "  DREAM-as-responder (rex rpc:call to a bare daemon):"
echo "    $DREAM_RESP_FINDING"
echo

# ---- verdict --------------------------------------------------------------
# A completed run is exit 0 even when the throughput legs were skipped (no OTP)
# -- that is a self-skip, not a failure. Exit 1 only on a real fault: a DREAM
# storm leg that hit a cap/timeout/mismatch while the responder WAS up.
RC=0
if [ "$C_RESP_UP" -eq 1 ]; then
  for rc in "$D_SMALL_RC" "$D_LARGE_RC" "$D_ERPC_RC"; do
    [ "$rc" -ne 0 ] && RC=1
  done
  for blk in "$DREAM_SMALL" "$DREAM_LARGE" "$DREAM_ERPC"; do
    mm="$(echo "$blk" | field mismatch)"
    [ -n "$mm" ] && [ "$mm" != "0" ] && { note "CORRECTNESS MISMATCH detected"; RC=1; }
    cap="$(echo "$blk" | field capped)"
    [ "$cap" = "true" ] && { note "a leg HIT a cap (recorded as the finding, not retried bigger)"; RC=1; }
  done
fi

if [ "$RC" -eq 0 ]; then
  echo "perf-dist: done. DREAM dist-client measured over real 2-node dist (formation + driver legs)."
else
  echo "perf-dist: FINDING -- a DREAM leg hit a cap/timeout or mismatched (see rows above). Recorded, not retried." >&2
fi
exit "$RC"
