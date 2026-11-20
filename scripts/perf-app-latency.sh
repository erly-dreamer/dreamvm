#!/usr/bin/env bash
#
# perf-app-latency.sh -- the application-latency AGGREGATE application perf gate
# (ADR 0019; docs/process/backlog.md "## application-latency"). The HARD v0.6
# release-readiness perf gate.
#
# WHAT THIS IS
#   The aggregate sibling of `scripts/perf-phoenix-liveview-load.sh`. Where that
#   rig verdicts each Class-1 sub-workload's ratio INDIVIDUALLY against 1.5x,
#   THIS rig drives the ADR-0019 weighted MIXED basket (compute + GC + JSON +
#   ETS + messaging, all at once) and computes ONE aggregate verdict: the
#   request-weighted GEOMETRIC mean of the per-class ratios, with an anti-cliff
#   floor and a zero-error condition, GATED at +S1.
#
#   It reuses this script's older sibling wholesale for the boot machinery:
#   the same assembled Phoenix daemon and the same mise-pinned OTP `erl`,
#   the same compiled `dream_acceptance` Phoenix app, the same shared
#   HTTPS sys.config + minted PKI, the same `+S N` matched-scheduler knob. The
#   ONLY new pieces are: (1) it drives `ws-load-client --mode mixed` (the
#   weighted basket) instead of per-mode runs, (2) it snapshots the in-VM
#   attribution counters ON THE LIVE WORKLOAD VMs before + after each load
#   window (see ATTRIBUTION below), and (3) the verdict math is the geomean
#   aggregate in scripts/perf_app_latency_verdict.py (offline-unit-tested by
#   scripts/test_perf_app_latency_verdict.py).
#
# ATTRIBUTION (live-node, not a standalone idle baseline)
#   The attribution stage answers "if the basket missed, was it GC, scheduler,
#   or dispatch?" -- and it MUST do so against the SAME process that served the
#   load, not a transient idle host VM. So this rig names both VMs (a private
#   EPMD + a shared cookie) and probes the LIVE node before + after the window:
#     - DREAM  : `dream cluster rpc <node> erlang statistics <key>` -- a
#                transient hidden node dials the running daemon over dist and
#                reads `erlang:statistics(reductions|garbage_collection)`.
#     - C BEAM : `erl_call -a 'erlang statistics [<key>]'` against the live
#                `erl` node (same private EPMD/cookie), reading the SAME keys
#                plus `scheduler_wall_time` (DREAM has no scheduler_wall_time
#                system_flag -- it raises badarg -- so that one key is C-BEAM-
#                only and reported as such, never faked).
#   The table prints per-leg, per-key DELTAS (after - before) over the window:
#   reductions-delta is the dispatch+mailbox proxy, gc-delta is GC, and the
#   C BEAM scheduler_wall_time active/total is scheduler utilisation.
#
# THE METRIC (ADR 0019, see scripts/perf_app_latency_verdict.py for the authority)
#   The GATING basket is the four REAL-APPLICATION classes only -- pingpong,
#   fanout, presence, http -- run concurrently (weights 40/0/15/10/20). They are
#   all latency classes: r_c = DREAM_p99 / CBEAM_p99 (lower is better).
#   aggregate = request-weighted GEOMETRIC mean of r_c. PASS iff ALL of:
#     (1) aggregate <= 1.5
#     (2) no class r_c > 3.0   (anti-cliff floor)
#     (3) zero request errors
#   GATED at +S1. +S{4,32} are MANDATORY-to-run + report but inform the R6
#   scheduler lever, NOT the verdict.
#
#   `saturation` is a synthetic max-rate DIAGNOSTIC (ADR 0020 +
#   docs/perf/experiments/meter-fix.md): it is weighted 0 here (NOT co-loaded --
#   on one +S1 scheduler it starved the gating classes, inflating fanout 3.9x ->
#   96x) and measured in ISOLATION by the sibling perf-phoenix-liveview-load.sh.
#   `fib` is the analogous compute diagnostic via perf-throughput.sh. Neither
#   gates this aggregate.
#
# MATCHED +S DISCIPLINE
#   Both legs ALWAYS run at the SAME +S N in a given pass (NEVER unmatched: OTP
#   erl defaults +S to ncpu while the DREAM daemon defaults to 1, which would be
#   apples-to-oranges). The per-pass header records N; this script refuses to
#   print a ratio without N in that header.
#
# HONEST EXPECTATION (ADR 0019 / ADR 0023 / backlog)
#   This likely FAILS at +S1 on the fanout class (the per-class r_c>3.0 ceiling
#   fires at ~3.9x) -- that is the POINT: it names the dispatch/scheduler lever
#   on a REAL app, the evidence that re-arms substrate-vs-JIT. A pass needs the
#   dispatch cliff (the JIT, dreamvm-core-jit.md) and/or R6 scheduler
#   scaling (dreamvm-core-actor.md). With saturation no longer co-loaded, the gating
#   numbers now reflect each class's real (isolated-equivalent) ratio, not the
#   single-scheduler co-load starvation the old basket measured.
#
# USAGE
#   scripts/perf-app-latency.sh                  # full gate, +S{1,4,32}
#   SCHED_LIST="1" scripts/perf-app-latency.sh   # just the +S1 gate
#   CLIENTS=64 DURATION_MS=10000 scripts/perf-app-latency.sh
#   PERF=1 scripts/perf-app-latency.sh           # opt-in perf record (if perf exists)
#   DREAM_BIN=/path/to/dreamvm-cli scripts/perf-app-latency.sh
#
# ENV OVERRIDES
#   SCHED_LIST   space-separated matched +S counts to run (default "1 4 32").
#                The FIRST entry that equals 1 is the GATING pass; the rest are
#                reported scaling. If "1" is absent the run prints a loud note
#                and gates on the lowest N present (still reports the rest).
#   CLIENTS      total mixed-basket clients per leg (default 48).
#   DURATION_MS  load duration per leg per pass, ms (default 8000).
#   MIX_WEIGHTS  the basket weights (default 40,0,15,10,20 -- the four real-app
#                classes gating; saturation weighted 0, never co-loaded). A
#                class weighted 0 is dropped from the basket entirely.
#   MIX_SEED     deterministic class-assignment seed (default 1).
#   PIPELINE/BUMPS/CHURNS/WORK_N/WORK_SIZE -- per-class sub-driver knobs
#                (defaults 8 / 50 / 30 / 64 / 4).
#   VSZ_CAP      ulimit -v address-space cap GiB per VM (default 8; the
#                remaining-perf-rigs.md S4 fallback when systemd-run is absent).
#   MEM_CAP      systemd MemoryMax per VM when systemd-run --user works (default 4G).
#   COOKIE       shared distribution cookie for the named VMs + the attribution
#                probers (default applatencycookie). Both legs use the SAME cookie.
#   PERF         if set AND `perf` exists, wrap the DREAM daemon in `perf record`;
#                else a printed note ("this host has no perf").
#   DREAM_BIN    assembled Phoenix executable path (default: auto-built).
#   KEEP_TMP     if set, leave the temp dir for inspection.
#
# EXIT STATUS
#   0  the gating (+S1) pass PASSED the 3-condition verdict, OR the run
#      self-skipped green (toolchain/ebins/binary absent).
#   1  the gating pass FAILED a condition, a leg could not boot, or a build failed.
#
# SELF-SKIP-GREEN: in a toolchain-bare env (no mise OTP, no built release
# dreamvm-cli, no acceptance ebins) this prints a skip note and exits 0, so it
# never fails CI on a box that simply cannot run it.
#
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

SCHED_LIST="${SCHED_LIST:-1 4 32}"
CLIENTS="${CLIENTS:-48}"
DURATION_MS="${DURATION_MS:-8000}"
MIX_WEIGHTS="${MIX_WEIGHTS:-40,0,15,10,20}"
MIX_SEED="${MIX_SEED:-1}"
PIPELINE="${PIPELINE:-8}"
BUMPS="${BUMPS:-50}"
CHURNS="${CHURNS:-30}"
WORK_N="${WORK_N:-64}"
WORK_SIZE="${WORK_SIZE:-4}"
VSZ_CAP="${VSZ_CAP:-8}"
MEM_CAP="${MEM_CAP:-4G}"
COOKIE="${COOKIE:-applatencycookie}"

VERDICT_PY="$SCRIPT_DIR/perf_app_latency_verdict.py"

fail() { echo "perf-app-latency: $*" >&2; exit 1; }
note() { echo "perf-app-latency: $*" >&2; }

# Bound graceful teardown so a stalled VM fails with its final diagnostics.
stop_daemon_bounded() {
  local pid="$1" seconds="$2" log="$3" tick
  kill -TERM "$pid" 2>/dev/null || true
  for ((tick = 0; tick < seconds * 10; tick++)); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.1
  done
  if kill -0 "$pid" 2>/dev/null; then
    note "daemon shutdown timed out; last log lines:"
    tail -30 "$log" >&2
    kill -KILL "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    fail "daemon did not exit within ${seconds}s after SIGTERM"
  fi
  wait "$pid" 2>/dev/null
}
# Self-skip-green: print a note and exit 0 (the rig must NOT fail in a bare env).
skip_green() { echo "perf-app-latency: SKIP (green): $*" >&2; echo "  OVERALL: SKIPPED (prerequisite absent) -- exit 0"; exit 0; }

# ---------------------------------------------------------------------------
# Tooling preflight -- SELF-SKIP-GREEN on any missing prerequisite.
# ---------------------------------------------------------------------------
command -v python3 >/dev/null 2>&1 || skip_green "python3 not found"
command -v cargo   >/dev/null 2>&1 || skip_green "cargo not found"
command -v openssl >/dev/null 2>&1 || skip_green "openssl not found (HTTPS PKI)"
command -v mise    >/dev/null 2>&1 || skip_green "mise not found (needed for pinned erl)"
mise exec -- erl -version >/dev/null 2>&1 || skip_green "mise erl not runnable (run 'mise install')"
# Attribution prerequisites: a private EPMD names the live VMs, and erl_call is
# the C BEAM control-plane probe (DREAM uses `cluster rpc` from its own binary).
# `epmd`/`erl_call` have no `-version`; a bare invocation prints a usage banner
# (non-empty stdout/stderr) when the binary is runnable -- mirrors the
# epmd_available() shape in perf-dist-throughput.sh.
[ -n "$(mise exec -- epmd -port 65111 -names 2>&1 | head -1)" ] \
  || skip_green "mise epmd not runnable (needed to name the live VMs for attribution)"
mise exec -- erl_call 2>&1 | grep -qi "usage" \
  || skip_green "mise erl_call not runnable (the C BEAM attribution probe)"
[ -f "$VERDICT_PY" ] || fail "verdict module missing: $VERDICT_PY"

OTP_REL="$(mise exec -- erl -noshell -eval \
  'io:format("~s",[erlang:system_info(otp_release)]), halt().' 2>/dev/null)"

# ---------------------------------------------------------------------------
# Acceptance ebins must exist BEFORE we spend a build -- self-skip if absent.
# (Mirrors perf-phoenix-liveview-load.sh's ebin discovery.)
# ---------------------------------------------------------------------------
PHX_LIB="$ROOT/acceptance/phoenix_app/_build/prod/lib"
[ -d "$PHX_LIB" ] || skip_green "acceptance ebins not built (run: just acceptance-fixtures)"

# Resolve the pinned installs through mise (see perf-subsystems.sh); a
# hardcoded version path survives an OTP or Elixir bump and silently mixes
# stale stdlib ebins into the run. Resolved from $ROOT because, unlike the
# other perf rigs, this script does not cd there and `mise where` reads the
# pin of its own working directory.
MISE_OTP="$(cd "$ROOT" && mise where erlang 2>/dev/null)"
MISE_ELIXIR="$(cd "$ROOT" && mise where elixir 2>/dev/null)"
[ -n "$MISE_OTP" ]    || skip_green "pinned mise erlang not found; run 'mise install'"
[ -n "$MISE_ELIXIR" ] || skip_green "pinned mise elixir not found; run 'mise install'"
OTP_LIB="$MISE_OTP/lib"
ELIXIR_LIB="$MISE_ELIXIR/lib"
[ -d "$OTP_LIB" ]    || skip_green "OTP lib dir missing: $OTP_LIB"
[ -d "$ELIXIR_LIB" ] || skip_green "Elixir lib dir missing: $ELIXIR_LIB"

# ---------------------------------------------------------------------------
# Build: assembled Phoenix host + the ws-load-client driver. The Phoenix
# application supervises Rust-native process types, so the stock executable is
# not a valid host for this workload.
# ---------------------------------------------------------------------------
TARGET_DIR="$(cd "$ROOT" && cargo metadata --no-deps --format-version 1 2>/dev/null \
  | python3 -c "import json,sys; print(json.load(sys.stdin)['target_directory'])")"
[ -n "$TARGET_DIR" ] || fail "could not resolve cargo target_directory"

if [ -n "${DREAM_BIN:-}" ]; then
  [ -x "$DREAM_BIN" ] || fail "DREAM_BIN not executable: $DREAM_BIN"
else
  note "building assembled Phoenix host ..."
  ( cd "$ROOT" && cargo build --release -p dreamvm-cli ) >&2 \
    || fail "release build of dreamvm-cli failed"
  "$TARGET_DIR/release/dreamvm" build \
    --manifest "$ROOT/acceptance/phoenix-dev.dream.build.toml" \
    --locked --output "$TARGET_DIR/release/dreamvm-phoenix-dev" >&2 \
    || fail "assembled Phoenix build failed"
  DREAM_BIN="$TARGET_DIR/release/dreamvm-phoenix-dev"
  [ -x "$DREAM_BIN" ] || fail "assembled Phoenix executable not found: $DREAM_BIN"
fi

if [ -x "$TARGET_DIR/release/ws-load-client" ]; then
  LOAD_BIN="$TARGET_DIR/release/ws-load-client"
else
  note "building release ws-load-client ..."
  ( cd "$ROOT" && cargo build --release -p dreamvm-acceptance --bin ws-load-client ) >&2 \
    || fail "release build of ws-load-client failed"
  LOAD_BIN="$TARGET_DIR/release/ws-load-client"
fi
[ -x "$LOAD_BIN" ] || skip_green "ws-load-client not present and not buildable"

# Collect every <app>/ebin dir under the three roots (OTP, Elixir, the app).
collect_ebins() { find "$1" -mindepth 2 -maxdepth 2 -type d -name ebin 2>/dev/null; }
EBIN_DIRS=()
while IFS= read -r d; do EBIN_DIRS+=("$d"); done < <(collect_ebins "$OTP_LIB")
while IFS= read -r d; do EBIN_DIRS+=("$d"); done < <(collect_ebins "$ELIXIR_LIB")
while IFS= read -r d; do EBIN_DIRS+=("$d"); done < <(collect_ebins "$PHX_LIB")
[ "${#EBIN_DIRS[@]}" -gt 0 ] || skip_green "no ebin dirs discovered"

# ---------------------------------------------------------------------------
# Resource guards (remaining-perf-rigs.md Section 4): prefer systemd-run --user
# (caps RSS, reaps the tree), fall back to `ulimit -v` (VSZ) + `timeout`. This
# host has no user DBus session, so the fallback is the live path; both are
# defined so the rig is portable.
# ---------------------------------------------------------------------------
SYSTEMD_OK=0
if command -v systemd-run >/dev/null 2>&1 && systemd-run --user --scope -- true >/dev/null 2>&1; then
  SYSTEMD_OK=1
  note "resource guard: systemd-run --user (MemoryMax=$MEM_CAP, MemorySwapMax=0)"
else
  note "resource guard: ulimit -v ${VSZ_CAP}GiB + timeout (systemd-run --user unavailable)"
fi
# Per-VM wall-clock kill: 4x the load duration plus generous boot headroom.
VM_TIMEOUT_S=$(( (DURATION_MS / 1000) * 4 + 120 ))

# guard_run <logfile> <cmd...> : run a VM under the active guard, backgrounded.
# Sets GUARD_PID to the launched pid. The ulimit is applied in a subshell so it
# does not clamp this orchestrator.
guard_run() {
  local logf="$1"; shift
  if [ "$SYSTEMD_OK" -eq 1 ]; then
    systemd-run --user --scope \
      -p "MemoryMax=$MEM_CAP" -p MemorySwapMax=0 -p "RuntimeMaxSec=$VM_TIMEOUT_S" \
      -- "$@" > "$logf" 2>&1 &
  else
    ( ulimit -v "$(( VSZ_CAP * 1024 * 1024 ))" 2>/dev/null
      exec timeout --signal=KILL "${VM_TIMEOUT_S}s" "$@" ) > "$logf" 2>&1 &
  fi
  GUARD_PID=$!
}

# PERF=1 opt-in: wrap the DREAM daemon in perf record IF perf exists, else note.
PERF_PREFIX=()
if [ -n "${PERF:-}" ]; then
  if command -v perf >/dev/null 2>&1; then
    note "PERF=1: wrapping DREAM daemon in 'perf record' (OS flamegraph confirmation)"
    PERF_PREFIX=( perf record -g -o "perf-app-latency.data" -- )
  else
    note "PERF=1 requested but this host has no 'perf' -- skipping the OS flamegraph (note)"
  fi
fi

# ---------------------------------------------------------------------------
# Temp workspace + HTTPS PKI (self-signed CA + localhost leaf). Same as the
# sibling rig; the client always offers a leaf cert.
# ---------------------------------------------------------------------------
TMP="$(mktemp -d "${TMPDIR:-/tmp}/dream-app-latency.XXXXXX")"
DREAM_PID=""; CBEAM_PID=""; EPMD_PID=""; EPMD_PORT=""
# shellcheck disable=SC2329  # invoked indirectly via the EXIT trap below.
cleanup() {
  trap - EXIT INT TERM
  for p in "$DREAM_PID" "$CBEAM_PID" "$EPMD_PID"; do
    [ -n "$p" ] && kill -TERM "$p" 2>/dev/null
  done
  sleep 0.3
  for p in "$DREAM_PID" "$CBEAM_PID" "$EPMD_PID"; do
    [ -n "$p" ] && kill -KILL "$p" 2>/dev/null
  done
  for p in "$DREAM_PID" "$CBEAM_PID" "$EPMD_PID"; do
    [ -n "$p" ] && wait "$p" 2>/dev/null || true
  done
  if [ -z "${KEEP_TMP:-}" ]; then rm -rf "$TMP"; fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

free_port() { python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1]);s.close()'; }

# ---------------------------------------------------------------------------
# Private EPMD on an ephemeral port: names both live VMs (DREAM daemon +
# C BEAM erl) so the attribution probers can dial them over dist. Mirrors
# scripts/perf-dist-throughput.sh's private-epmd discipline (no contention with
# a host epmd, reaped on exit). Without named VMs the attribution stage cannot
# reach the LIVE process that served the load.
# ---------------------------------------------------------------------------
EPMD_PORT="$(free_port)"
mise exec -- epmd -relaxed_command_check -port "$EPMD_PORT" \
  >"$TMP/epmd.log" 2>&1 &
EPMD_PID=$!
EPMD_READY=0
for _ in 1 2 3 4 5 6 7 8 9 10; do
  if python3 -c "import socket;socket.create_connection(('127.0.0.1',$EPMD_PORT),0.2).close()" 2>/dev/null; then
    EPMD_READY=1
    break
  fi
  kill -0 "$EPMD_PID" 2>/dev/null || break
  sleep 0.2
done
[ "$EPMD_READY" -eq 1 ] || fail "could not start private epmd on $EPMD_PORT"
EPMD_ADDR="127.0.0.1:$EPMD_PORT"
note "private epmd on $EPMD_ADDR; shared cookie '$COOKIE'"

note "minting HTTPS PKI in $TMP ..."
openssl req -x509 -newkey rsa:2048 -nodes -keyout "$TMP/ca.key" -out "$TMP/ca.pem" \
  -subj "/CN=dream-app-latency-ca" -days 2 >/dev/null 2>&1 || fail "CA gen failed"
openssl req -newkey rsa:2048 -nodes -keyout "$TMP/leaf.key" -out "$TMP/leaf.csr" \
  -subj "/CN=localhost" >/dev/null 2>&1 || fail "leaf CSR failed"
cat > "$TMP/san.ext" <<EOF
subjectAltName = DNS:localhost, IP:127.0.0.1
EOF
openssl x509 -req -in "$TMP/leaf.csr" -CA "$TMP/ca.pem" -CAkey "$TMP/ca.key" \
  -CAcreateserial -out "$TMP/leaf.pem" -days 2 -extfile "$TMP/san.ext" >/dev/null 2>&1 \
  || fail "leaf sign failed"
CA="$TMP/ca.pem"; CERT="$TMP/leaf.pem"; KEY="$TMP/leaf.key"

# Shared sys.config (HTTPS-only on $port, the leaf cert/key, the PubSub server).
# Identical Erlang term form on both VMs (BEAM-compat: same input, same boot).
write_sys_config() {
  local port="$1" out="$2"
  cat > "$out" <<EOF
[
  {dream_acceptance, [
    {'Elixir.DreamAcceptanceWeb.Endpoint', [
      {server, true},
      {adapter, 'Elixir.Bandit.PhoenixAdapter'},
      {http, false},
      {https, [
        {ip, {127,0,0,1}},
        {port, ${port}},
        {certfile, "${CERT}"},
        {keyfile, "${KEY}"},
        {thousand_island_options, [{num_acceptors, 20}]}
      ]},
      {secret_key_base, <<"acceptance-applatency-secret-not-for-production-padding-padding-padding">>},
      {pubsub_server, 'Elixir.DreamAcceptance.PubSub'},
      {live_view, [{signing_salt, <<"acceptance">>}]},
      {url, [{host, <<"localhost">>}]}
    ]}
  ]}
].
EOF
}

# Wait until a TCP port accepts (or a known pid dies / timeout). (From sibling.)
wait_port() {
  local port="$1" deadline_s="$2" pid="$3"
  local end=$(( $(date +%s) + deadline_s ))
  while [ "$(date +%s)" -lt "$end" ]; do
    if python3 -c "import socket,sys; s=socket.socket(); s.settimeout(0.2);
sys.exit(0 if s.connect_ex(('127.0.0.1',$port))==0 else 1)" 2>/dev/null; then
      return 0
    fi
    if [ -n "$pid" ] && ! kill -0 "$pid" 2>/dev/null; then
      note "process $pid exited before binding port $port"
      return 1
    fi
    sleep 0.2
  done
  return 1
}

# Pre-build the PA args + the DREAM code-path toml fragment once (reused per pass).
PA_ARGS=()
for d in "${EBIN_DIRS[@]}"; do PA_ARGS+=( -pa "$d" ); done

write_dream_toml() {
  local out="$1"
  {
    echo "[code]"
    printf 'paths = ['
    local first=1
    for d in "${EBIN_DIRS[@]}"; do
      if [ "$first" -eq 1 ]; then first=0; else printf ', '; fi
      printf '"%s"' "$d"
    done
    printf ']\n\n'
    echo "[boot]"
    echo 'start_apps = ["dream_acceptance"]'
  } > "$out"
}

# ---------------------------------------------------------------------------
# LIVE-NODE attribution snapshots.
#
# Each `snapshot` reads the in-VM counters at ONE instant FROM THE LIVE
# WORKLOAD VM and writes them as a JSON line. The pass takes a BEFORE snapshot
# immediately before driving load and an AFTER snapshot immediately after; the
# per-key deltas (after - before) are the attribution. Because the probe dials
# the running daemon / erl node, the deltas reflect the REAL load window, not a
# transient idle host VM.
#
# Counter renders differ per leg and are normalised by attr_parse.py:
#   - DREAM (`cluster rpc`)  prints the erly_etf::Term in Rust-Debug form, e.g.
#       reductions          -> Tuple([SmallInteger(40), SmallInteger(0)])
#       garbage_collection  -> Tuple([SmallInteger(65), Integer(42775), SmallInteger(0)])
#     (big counters render as Integer(i32) / BigInt(BigInt { digits: [...] })).
#   - C BEAM (`erl_call`)    prints the Erlang term text, e.g.
#       reductions          -> {215213, 1054}
#       scheduler_wall_time -> [{1,A,T},{2,...},...]
# attr_parse.py extracts the leading integer(s) from either render.

# DREAM: read one statistics key off the LIVE daemon via `cluster rpc`. Prints
# the raw Rust-Debug Term render on stdout (or empty on failure). reductions and
# garbage_collection only; DREAM has no scheduler_wall_time system_flag.
dream_stat() {
  local node="$1" key="$2"
  "$DREAM_BIN" cluster rpc "$node" erlang statistics --arg "$key" \
    --name "dream_attr@127.0.0.1" --cookie "$COOKIE" \
    --epmd-address "$EPMD_ADDR" --timeout-ms 15000 2>/dev/null
}

# C BEAM: read one statistics key off the LIVE erl node via erl_call. Prints the
# Erlang term text on stdout (or empty on failure).
cbeam_stat() {
  local node="$1" key="$2"
  ERL_EPMD_PORT="$EPMD_PORT" mise exec -- erl_call \
    -name "$node" -c "$COOKIE" \
    -a "erlang statistics [$key]" -timeout 15 2>/dev/null
}

# Take one live-VM snapshot to $out as a JSON line. $leg is dream|cbeam.
# Always emits reductions/gc_count/gc_words; scheduler_wall_time only for the
# C BEAM leg (DREAM's flag raises badarg, so it is reported as null, never faked).
snapshot() {
  local leg="$1" node="$2" out="$3"
  local red gc swt
  if [ "$leg" = "dream" ]; then
    red="$(dream_stat "$node" reductions)"
    gc="$(dream_stat "$node" garbage_collection)"
    swt=""   # unimplemented on DREAM
  else
    red="$(cbeam_stat "$node" reductions)"
    gc="$(cbeam_stat "$node" garbage_collection)"
    swt="$(cbeam_stat "$node" scheduler_wall_time)"
  fi
  RED="$red" GC="$gc" SWT="$swt" python3 - "$out" <<'PY'
import os, sys, re, json

def ints(s):
    # Reconstruct any integer from a Rust-Debug Term or an Erlang term text.
    # BigInt(BigInt { sign: Positive, digits: [a, b, c] }) -> little-endian b256.
    out = []
    if not s:
        return out
    s = s.strip()
    # Pull BigInt blocks first (and blank them so their inner ints aren't
    # double-counted), reconstructing each from its little-endian digit list.
    def big(m):
        neg = "Negative" in m.group(1)
        digs = [int(x) for x in re.findall(r"\d+", m.group(2))]
        v = 0
        for d in reversed(digs):
            v = v * 256 + d
        out.append(-v if neg else v)
        return " "  # erase
    s = re.sub(r"BigInt\s*\{([^}]*?)digits:\s*\[([^\]]*)\]\s*\}", big, s)
    # Remaining SmallInteger(N)/Integer(N) (Rust) or bare ints (Erlang text).
    # Drop variant-name digits by stripping the wrappers to their value first.
    s = re.sub(r"(?:SmallInteger|Integer)\((-?\d+)\)", r" \1 ", s)
    out += [int(x) for x in re.findall(r"-?\d+", s)]
    return out

red = ints(os.environ.get("RED", ""))
gc  = ints(os.environ.get("GC", ""))
swt = os.environ.get("SWT", "").strip()

snap = {}
# reductions: {Total, SinceLast} -> Total is the first int.
if red:
    snap["reductions"] = red[0]
# garbage_collection: {NumGCs, WordsReclaimed, 0} -> first two ints.
if len(gc) >= 2:
    snap["gc_count"] = gc[0]
    snap["gc_words"] = gc[1]
# scheduler_wall_time: [{Id, Active, Total}, ...] -> sum Active, sum Total.
# C BEAM leg only; DREAM emits "" (flag unimplemented) -> left absent.
if swt and not swt.startswith("undefined"):
    nums = [int(x) for x in re.findall(r"-?\d+", swt)]
    # triples: id, active, total
    active = sum(nums[i+1] for i in range(0, len(nums) - 2, 3))
    total  = sum(nums[i+2] for i in range(0, len(nums) - 2, 3))
    nsch   = len(nums) // 3
    snap["wall_active"] = active
    snap["wall_total"] = total
    snap["schedulers"] = nsch

with open(sys.argv[1], "w") as f:
    f.write(json.dumps(snap) + "\n")
PY
}

# Drive the mixed basket against one already-running endpoint; write the
# per-class JSON lines to "$out".
run_mixed_against() {
  local port="$1" out="$2"
  "$LOAD_BIN" --mode mixed --port "$port" --ca "$CA" --cert "$CERT" --key "$KEY" \
    --clients "$CLIENTS" --duration-ms "$DURATION_MS" \
    --mix-weights "$MIX_WEIGHTS" --mix-seed "$MIX_SEED" \
    --pipeline "$PIPELINE" --bumps "$BUMPS" --churns "$CHURNS" \
    --work-n "$WORK_N" --work-size "$WORK_SIZE" \
    2> >(sed 's/^/      /' >&2) > "$out"
}

# ===========================================================================
# One matched-+S pass: boot DREAM, drive the basket + attribution, tear down;
# boot C BEAM, same; then compute the verdict for THIS N. The +S1 pass GATES.
# ===========================================================================
echo
echo "================================================================"
echo " application-latency AGGREGATE application perf gate -- DREAM vs C BEAM"
echo "================================================================"
echo "  app     : dream_acceptance (real TLS WS + HTTP /api/work; mixed basket)"
echo "  DREAM   : $DREAM_BIN (assembled Phoenix host)"
echo "  C BEAM  : mise OTP ${OTP_REL:-?} (29.0.1 pinned)"
echo "  host    : $(uname -sm), $(nproc) CPUs"
echo "  basket  : weights=$MIX_WEIGHTS seed=$MIX_SEED  (pingpong/fanout/presence/http gating; saturation=0, isolated diagnostic)"
echo "  load    : $CLIENTS clients, ${DURATION_MS}ms/leg/pass"
echo "  metric  : request-weighted GEOMEAN of per-class r_c; PASS = agg<=1.5 AND no r_c>3.0 AND 0 errors"
echo "  +S passes: $SCHED_LIST   (the +S1 pass GATES; others report the scaling axis)"
echo "  guard   : $( [ "$SYSTEMD_OK" -eq 1 ] && echo "systemd-run MemoryMax=$MEM_CAP" || echo "ulimit -v ${VSZ_CAP}GiB" ) + ${VM_TIMEOUT_S}s/VM timeout"
echo

OVERALL=0
GATED_ANY=0
# Determine the gating N: prefer 1; else the smallest N in the list.
GATE_N=""
for n in $SCHED_LIST; do
  if [ "$n" = "1" ]; then GATE_N=1; break; fi
done
if [ -z "$GATE_N" ]; then
  # shellcheck disable=SC2086  # SCHED_LIST is an intentionally word-split int list.
  GATE_N="$(printf '%s\n' $SCHED_LIST | sort -n | head -1)"
  note "WARNING: +S1 not in SCHED_LIST; gating on the lowest present (+S$GATE_N) -- the honest gate is +S1"
fi

for N in $SCHED_LIST; do
  echo "----------------------------------------------------------------"
  if [ "$N" = "$GATE_N" ]; then
    echo "  PASS +S$N  [GATING]"
  else
    echo "  PASS +S$N  [reported scaling -- NOT gating]"
  fi
  echo "----------------------------------------------------------------"

  PASS_DIR="$TMP/s$N"; mkdir -p "$PASS_DIR"

  # Per-pass live-VM node names (named so the attribution probers can dial the
  # RUNNING workload VM over the private EPMD).
  DREAM_NODE="dream_wl_s${N}@127.0.0.1"
  CBEAM_NODE="cbeam_wl_s${N}@127.0.0.1"

  # ---- LEG A: DREAM daemon at +S N ----
  DREAM_PORT="$(free_port)"
  DREAM_SYS="$PASS_DIR/dream-sys.config"; write_sys_config "$DREAM_PORT" "$DREAM_SYS"
  DREAM_TOML="$PASS_DIR/dream.toml"; write_dream_toml "$DREAM_TOML"
  note "booting DREAM daemon (+S $N) as $DREAM_NODE on HTTPS port $DREAM_PORT ..."
  guard_run "$PASS_DIR/dream.log" \
    "${PERF_PREFIX[@]}" "$DREAM_BIN" daemon --config "$DREAM_TOML" --sys-config "$DREAM_SYS" \
    --name "$DREAM_NODE" --cookie "$COOKIE" --epmd-address "$EPMD_ADDR" \
    -- +S "$N"
  DREAM_PID="$GUARD_PID"
  if ! wait_port "$DREAM_PORT" 90 "$DREAM_PID"; then
    note "DREAM (+S$N) did not come up; last log lines:"; tail -20 "$PASS_DIR/dream.log" >&2
    OVERALL=1; kill -KILL "$DREAM_PID" 2>/dev/null; DREAM_PID=""; continue
  fi
  sleep 2  # warm-up: first-request autoloads settle before timing.
  note "DREAM up; snapshotting attribution + driving mixed basket ..."
  # Live-VM attribution: BEFORE snapshot, drive load, AFTER snapshot. The deltas
  # bracket exactly the load window on the process that served it.
  snapshot dream "$DREAM_NODE" "$PASS_DIR/dream-attr-before.json"
  run_mixed_against "$DREAM_PORT" "$PASS_DIR/dream-mixed.txt"
  snapshot dream "$DREAM_NODE" "$PASS_DIR/dream-attr-after.json"
  stop_daemon_bounded "$DREAM_PID" 30 "$PASS_DIR/dream.log"
  DREAM_PID=""

  # ---- LEG B: C BEAM (erl) at +S N, same ebins + sys.config ----
  CBEAM_PORT="$(free_port)"
  CBEAM_SYS="$PASS_DIR/cbeam-sys.config"; write_sys_config "$CBEAM_PORT" "$CBEAM_SYS"
  CBEAM_SYS_BASE="${CBEAM_SYS%.config}"  # erl wants the path WITHOUT .config
  note "booting C BEAM (erl +S $N) as $CBEAM_NODE on HTTPS port $CBEAM_PORT ..."
  # The boot -eval spawns a PERSISTENT keeper that holds scheduler_wall_time on
  # for the whole node lifetime: OTP refcounts the flag to the enabling process,
  # so a transient erl_call -a would see it disabled again before the next read.
  # The keeper enables it and blocks in receive, keeping the refcount > 0.
  guard_run "$PASS_DIR/cbeam.log" \
    env "ERL_EPMD_PORT=$EPMD_PORT" mise exec -- erl -noshell +S "$N" \
    -name "$CBEAM_NODE" -setcookie "$COOKIE" -epmd_port "$EPMD_PORT" \
    "${PA_ARGS[@]}" -config "$CBEAM_SYS_BASE" \
    -eval 'spawn(fun() -> erlang:system_flag(scheduler_wall_time, true), receive stop -> ok end end), application:ensure_all_started(dream_acceptance), io:format("dream_acceptance started~n").'
  CBEAM_PID="$GUARD_PID"
  if ! wait_port "$CBEAM_PORT" 90 "$CBEAM_PID"; then
    note "C BEAM (+S$N) did not come up; last log lines:"; tail -20 "$PASS_DIR/cbeam.log" >&2
    OVERALL=1; kill -KILL "$CBEAM_PID" 2>/dev/null; CBEAM_PID=""; continue
  fi
  sleep 2
  note "C BEAM up; snapshotting attribution + driving mixed basket ..."
  snapshot cbeam "$CBEAM_NODE" "$PASS_DIR/cbeam-attr-before.json"
  run_mixed_against "$CBEAM_PORT" "$PASS_DIR/cbeam-mixed.txt"
  snapshot cbeam "$CBEAM_NODE" "$PASS_DIR/cbeam-attr-after.json"
  stop_daemon_bounded "$CBEAM_PID" 30 "$PASS_DIR/cbeam.log"
  CBEAM_PID=""

  # ---- Verdict for this N ----
  # Build the verdict payload from the two per-class JSON streams. The python
  # helper below picks each class's r-metric per direction (saturation =
  # throughput, rest = p99) and emits the {"classes":[...]} the verdict module
  # eats. It REFUSES to proceed if a class is missing from either leg (an
  # unmatched basket must never silently produce a ratio).
  is_gating="false"; [ "$N" = "$GATE_N" ] && is_gating="true"
  PAYLOAD="$(python3 - "$PASS_DIR/dream-mixed.txt" "$PASS_DIR/cbeam-mixed.txt" \
                       "$N" "$is_gating" "$MIX_WEIGHTS" <<'PY'
import sys, json
d_path, c_path, n, gating, weights_spec = sys.argv[1:6]

def parse_mixed(path):
    classes = {}
    with open(path) as f:
        for line in f:
            line = line.strip()
            if not line.startswith("{"):
                continue
            try:
                obj = json.loads(line)
            except Exception:
                continue
            if obj.get("mode") == "mixed" and "class" in obj:
                classes[obj["class"]] = obj
    return classes

d = parse_mixed(d_path)
c = parse_mixed(c_path)

# Direction per class: saturation = throughput, rest = p99 latency.
DIRECTION = {"pingpong":"latency","saturation":"throughput",
             "fanout":"latency","presence":"latency","http":"latency"}
# Parse the basket weights (positional a,b,c,d,e in canonical order).
ORDER = ["pingpong","saturation","fanout","presence","http"]
wparts = [p.strip() for p in weights_spec.split(",")]
weights = {}
if len(wparts) == 5 and all("=" not in p for p in wparts):
    for k, v in zip(ORDER, wparts):
        weights[k] = int(v)

out_classes = []
for name in ORDER:
    # A class explicitly weighted 0 is NOT in the gating basket (the
    # methodology decision: `saturation` is a synthetic diagnostic measured
    # in isolation by the sibling rig, never co-loaded -- see
    # docs/perf/experiments/meter-fix.md). Skip it entirely rather than
    # emit a misleading degenerate row.
    if weights and weights.get(name, 1) == 0:
        continue
    if name not in d or name not in c:
        # A GATING class (weight > 0) drew zero clients on one leg, or a leg
        # failed to record it. Emit it as a degenerate (inf-ratio) class so the
        # verdict fails LOUD rather than silently dropping a class from the basket.
        out_classes.append({"class": name, "dream": None, "cbeam": None,
                            "errors": 1, "weight": weights.get(name)})
        continue
    do, co = d[name], c[name]
    if DIRECTION[name] == "throughput":
        dv, cv = do.get("throughput_per_sec"), co.get("throughput_per_sec")
    else:
        dv, cv = do.get("p99_us"), co.get("p99_us")
    out_classes.append({
        "class": name,
        "dream": dv, "cbeam": cv,
        "errors": int(do.get("errors", 0) or 0) + int(co.get("errors", 0) or 0),
        "weight": weights.get(name),
    })

print(json.dumps({
    "classes": out_classes,
    "scheduler_label": "+S" + str(n),
    "gating": (gating == "true"),
}))
PY
)"
  [ -n "$PAYLOAD" ] || { note "+S$N: could not build verdict payload"; OVERALL=1; continue; }

  echo
  echo "  per-class ratios + verdict (+S$N):"
  echo "$PAYLOAD" | python3 "$VERDICT_PY"
  VRC=$?
  echo

  # Attribution table for this pass: per-leg, per-key DELTAS (after - before)
  # over the load window, taken ON THE LIVE WORKLOAD VM, plus a DREAM-vs-C-BEAM
  # column (reductions ratio = dispatch proxy; gc delta = GC).
  echo "  attribution (LIVE-VM in-VM counter deltas over the load window, DREAM vs C BEAM):"
  python3 - "$PASS_DIR/dream-attr-before.json" "$PASS_DIR/dream-attr-after.json" \
            "$PASS_DIR/cbeam-attr-before.json" "$PASS_DIR/cbeam-attr-after.json" <<'PY'
import sys, json

def load(p):
    try:
        with open(p) as f:
            return json.loads(f.read().strip())
    except Exception:
        return {}

db, da, cb, ca = (load(p) for p in sys.argv[1:5])

def delta(before, after, key):
    if key in before and key in after:
        return after[key] - before[key]
    return None

def fmt(v):
    return "-" if v is None else f"{v:,}"

# Per-leg deltas of the comparable keys (reductions + gc), read identically.
d_red = delta(db, da, "reductions"); c_red = delta(cb, ca, "reductions")
d_gc  = delta(db, da, "gc_count");   c_gc  = delta(cb, ca, "gc_count")
d_gw  = delta(db, da, "gc_words");   c_gw  = delta(cb, ca, "gc_words")
# scheduler_wall_time is C BEAM only (DREAM's system_flag raises badarg).
c_wa  = delta(cb, ca, "wall_active"); c_wt = delta(cb, ca, "wall_total")
c_util = (c_wa / c_wt) if (c_wa is not None and c_wt) else None
c_nsch = ca.get("schedulers")

print(f"    {'counter (delta over window)':<34}{'DREAM':>18}{'C BEAM':>18}")
print(f"    {'reductions (dispatch+mailbox)':<34}{fmt(d_red):>18}{fmt(c_red):>18}")
print(f"    {'gc collections':<34}{fmt(d_gc):>18}{fmt(c_gc):>18}")
print(f"    {'gc words reclaimed':<34}{fmt(d_gw):>18}{fmt(c_gw):>18}")
util_s = "-" if c_util is None else f"{c_util:.4f}"
nsch_s = "-" if c_nsch is None else str(c_nsch)
print(f"    {'scheduler utilisation (active/total)':<34}{'n/a':>18}{util_s:>18}")
print(f"    {'schedulers seen':<34}{'n/a':>18}{nsch_s:>18}")

# DREAM-vs-C-BEAM attribution: reductions ratio (dispatch proxy) + gc-words
# ratio (GC pressure proxy).
def ratio(d, c):
    if d is None or c in (None, 0):
        return None
    return d / c
red_r = ratio(d_red, c_red); gw_r = ratio(d_gw, c_gw)
print()
print(f"    attribution (DREAM/C BEAM, >1 = DREAM did more of that work):")
print(f"      reductions ratio (dispatch proxy): "
      + ("-" if red_r is None else f"{red_r:.2f}x"))
print(f"      gc-words ratio   (GC proxy)      : "
      + ("-" if gw_r is None else f"{gw_r:.2f}x"))
print(f"      scheduler util   (C BEAM only)   : " + util_s
      + ("" if c_util is None else f"  ({nsch_s} scheds)"))
print("    (reductions-delta ~ dispatch+mailbox; gc-delta ~ GC; scheduler_wall_time")
print("     is C-BEAM-only -- DREAM has no scheduler_wall_time system_flag (badarg).)")
PY
  echo

  if [ "$N" = "$GATE_N" ]; then
    GATED_ANY=1
    [ "$VRC" -ne 0 ] && OVERALL=1
  fi
done

echo "================================================================"
if [ "$GATED_ANY" -eq 0 ]; then
  note "no gating pass ran (boot failures?) -- treating as FAIL"
  OVERALL=1
fi
echo "  Convention: lower r_c is better; gating classes (pingpong/fanout/presence/http)"
echo "    = p99 latency (DREAM/CBEAM). saturation is an isolated diagnostic (sibling rig),"
echo "    not co-loaded here. GATE = the +S$GATE_N pass."
echo "  +S{4,32} passes are REPORTED scaling; they do NOT change the verdict"
echo "  (R6 socket-migration is the scheduler lever -- dreamvm-core-actor.md)."
echo
if [ "$OVERALL" -eq 0 ]; then
  echo "  OVERALL: PASS (the +S$GATE_N gate met all 3 conditions)"
else
  echo "  OVERALL: FAIL (the +S$GATE_N gate breached a condition; see the per-class table)"
fi
echo "================================================================"
exit "$OVERALL"
