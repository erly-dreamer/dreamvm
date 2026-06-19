#!/usr/bin/env bash
#
# perf-phase05-aggregate.sh -- the Phase-0.5 AGGREGATE application perf gate
# (ADR 0019; docs/process/backlog.md "## Phase 0.5"). The HARD v0.6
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
#   the same release `dreamvm-cli daemon` (flip-ON) and the same mise-pinned OTP
#   `erl`, the same compiled `dream_acceptance` Phoenix app, the same shared
#   HTTPS sys.config + minted PKI, the same `+S N` matched-scheduler knob. The
#   ONLY new pieces are: (1) it drives `ws-load-client --mode mixed` (the
#   weighted basket) instead of per-mode runs, (2) it samples the attribution
#   shim (scripts/phase05_attribution.escript) per run, and (3) the verdict math
#   is the geomean aggregate in scripts/phase05_verdict.py (offline-unit-tested
#   by scripts/test_phase05_verdict.py).
#
# THE METRIC (ADR 0019, see scripts/phase05_verdict.py for the authority)
#   Per class c, a single lower-is-better ratio r_c:
#     - saturation (throughput class) : r_c = CBEAM_throughput / DREAM_throughput
#     - everyone else (latency class) : r_c = DREAM_p99 / CBEAM_p99
#   aggregate = request-weighted GEOMETRIC mean of r_c (weights = the basket
#   mix 40/15/15/10/20). PASS iff ALL of:
#     (1) aggregate <= 1.5
#     (2) no class r_c > 3.0   (anti-cliff floor)
#     (3) zero request errors
#   GATED at +S1. +S{4,32} are MANDATORY-to-run + report but inform the R6
#   scheduler lever, NOT the verdict.
#
# MATCHED +S DISCIPLINE
#   Both legs ALWAYS run at the SAME +S N in a given pass (NEVER unmatched: OTP
#   erl defaults +S to ncpu while the DREAM daemon defaults to 1, which would be
#   apples-to-oranges). The per-pass header records N; this script refuses to
#   print a ratio without N in that header.
#
# HONEST EXPECTATION (ADR 0019 / backlog)
#   This likely FAILS at +S1 on the saturation + fanout classes (the per-class
#   r_c>3.0 ceiling fires) -- that is the POINT: it names the dispatch/scheduler
#   lever on a REAL app, the evidence that re-arms substrate-vs-JIT. A pass needs
#   the dispatch cliff (dreamvm-interp.md) and/or R6 socket migration
#   (dreamvm-sched.md), not the JIT.
#
# USAGE
#   scripts/perf-phase05-aggregate.sh                  # full gate, +S{1,4,32}
#   SCHED_LIST="1" scripts/perf-phase05-aggregate.sh   # just the +S1 gate
#   CLIENTS=64 DURATION_MS=10000 scripts/perf-phase05-aggregate.sh
#   PERF=1 scripts/perf-phase05-aggregate.sh           # opt-in perf record (if perf exists)
#   DREAM_BIN=/path/to/dreamvm-cli scripts/perf-phase05-aggregate.sh
#
# ENV OVERRIDES
#   SCHED_LIST   space-separated matched +S counts to run (default "1 4 32").
#                The FIRST entry that equals 1 is the GATING pass; the rest are
#                reported scaling. If "1" is absent the run prints a loud note
#                and gates on the lowest N present (still reports the rest).
#   CLIENTS      total mixed-basket clients per leg (default 48).
#   DURATION_MS  load duration per leg per pass, ms (default 8000).
#   MIX_WEIGHTS  the basket weights (default 40,15,15,10,20).
#   MIX_SEED     deterministic class-assignment seed (default 1).
#   PIPELINE/BUMPS/CHURNS/WORK_N/WORK_SIZE -- per-class sub-driver knobs
#                (defaults 8 / 50 / 30 / 64 / 4).
#   VSZ_CAP      ulimit -v address-space cap GiB per VM (default 8; the
#                remaining-perf-rigs.md S4 fallback when systemd-run is absent).
#   MEM_CAP      systemd MemoryMax per VM when systemd-run --user works (default 4G).
#   PERF         if set AND `perf` exists, wrap the DREAM daemon in `perf record`;
#                else a printed note ("this host has no perf").
#   DREAM_BIN    release dreamvm-cli path (default: auto-built).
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
MIX_WEIGHTS="${MIX_WEIGHTS:-40,15,15,10,20}"
MIX_SEED="${MIX_SEED:-1}"
PIPELINE="${PIPELINE:-8}"
BUMPS="${BUMPS:-50}"
CHURNS="${CHURNS:-30}"
WORK_N="${WORK_N:-64}"
WORK_SIZE="${WORK_SIZE:-4}"
VSZ_CAP="${VSZ_CAP:-8}"
MEM_CAP="${MEM_CAP:-4G}"

VERDICT_PY="$SCRIPT_DIR/phase05_verdict.py"
ATTR_ESCRIPT="$SCRIPT_DIR/phase05_attribution.escript"

fail() { echo "perf-phase05: $*" >&2; exit 1; }
note() { echo "perf-phase05: $*" >&2; }
# Self-skip-green: print a note and exit 0 (the rig must NOT fail in a bare env).
skip_green() { echo "perf-phase05: SKIP (green): $*" >&2; echo "  OVERALL: SKIPPED (prerequisite absent) -- exit 0"; exit 0; }

# ---------------------------------------------------------------------------
# Tooling preflight -- SELF-SKIP-GREEN on any missing prerequisite.
# ---------------------------------------------------------------------------
command -v python3 >/dev/null 2>&1 || skip_green "python3 not found"
command -v cargo   >/dev/null 2>&1 || skip_green "cargo not found"
command -v openssl >/dev/null 2>&1 || skip_green "openssl not found (HTTPS PKI)"
command -v mise    >/dev/null 2>&1 || skip_green "mise not found (needed for pinned erl)"
mise exec -- erl -version >/dev/null 2>&1 || skip_green "mise erl not runnable (run 'mise install')"
[ -f "$VERDICT_PY" ]   || fail "verdict module missing: $VERDICT_PY"
[ -f "$ATTR_ESCRIPT" ] || fail "attribution shim missing: $ATTR_ESCRIPT"

OTP_REL="$(mise exec -- erl -noshell -eval \
  'io:format("~s",[erlang:system_info(otp_release)]), halt().' 2>/dev/null)"

# ---------------------------------------------------------------------------
# Acceptance ebins must exist BEFORE we spend a build -- self-skip if absent.
# (Mirrors perf-phoenix-liveview-load.sh's ebin discovery.)
# ---------------------------------------------------------------------------
PHX_LIB="$ROOT/acceptance/phoenix_app/_build/prod/lib"
[ -d "$PHX_LIB" ] || skip_green "acceptance ebins not built (run: just acceptance-fixtures)"

OTP_LIB="$HOME/.local/share/mise/installs/erlang/29.0.1/lib"
ELIXIR_LIB="$HOME/.local/share/mise/installs/elixir/1.20.0-rc.6-otp-29/lib"
[ -d "$OTP_LIB" ]    || skip_green "OTP lib dir missing: $OTP_LIB"
[ -d "$ELIXIR_LIB" ] || skip_green "Elixir lib dir missing: $ELIXIR_LIB"

# ---------------------------------------------------------------------------
# Build: release dreamvm-cli + the ws-load-client driver. (Same as the sibling.)
# ---------------------------------------------------------------------------
TARGET_DIR="$(cd "$ROOT" && cargo metadata --no-deps --format-version 1 2>/dev/null \
  | python3 -c "import json,sys; print(json.load(sys.stdin)['target_directory'])")"
[ -n "$TARGET_DIR" ] || fail "could not resolve cargo target_directory"

if [ -n "${DREAM_BIN:-}" ]; then
  [ -x "$DREAM_BIN" ] || fail "DREAM_BIN not executable: $DREAM_BIN"
else
  # If a release binary already exists, prefer it (toolchain-bare-but-prebuilt
  # boxes self-skip on the missing toolchain above; here we have a toolchain).
  if [ -x "$TARGET_DIR/release/dreamvm-cli" ]; then
    DREAM_BIN="$TARGET_DIR/release/dreamvm-cli"
  else
    note "building release dreamvm-cli ..."
    ( cd "$ROOT" && cargo build --release -p dreamvm-cli ) >&2 \
      || fail "release build of dreamvm-cli failed"
    DREAM_BIN="$TARGET_DIR/release/dreamvm-cli"
  fi
  [ -x "$DREAM_BIN" ] || skip_green "release dreamvm-cli not present and not buildable"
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
    PERF_PREFIX=( perf record -g -o "perf-phase05.data" -- )
  else
    note "PERF=1 requested but this host has no 'perf' -- skipping the OS flamegraph (note)"
  fi
fi

# ---------------------------------------------------------------------------
# Temp workspace + HTTPS PKI (self-signed CA + localhost leaf). Same as the
# sibling rig; the client always offers a leaf cert.
# ---------------------------------------------------------------------------
TMP="$(mktemp -d "${TMPDIR:-/tmp}/dream-phase05.XXXXXX")"
DREAM_PID=""; CBEAM_PID=""
# shellcheck disable=SC2329  # invoked indirectly via the EXIT trap below.
cleanup() {
  for p in "$DREAM_PID" "$CBEAM_PID"; do
    [ -n "$p" ] && kill -TERM "$p" 2>/dev/null
  done
  sleep 0.3
  for p in "$DREAM_PID" "$CBEAM_PID"; do
    [ -n "$p" ] && kill -KILL "$p" 2>/dev/null
  done
  if [ -z "${KEEP_TMP:-}" ]; then rm -rf "$TMP"; fi
}
trap cleanup EXIT

note "minting HTTPS PKI in $TMP ..."
openssl req -x509 -newkey rsa:2048 -nodes -keyout "$TMP/ca.key" -out "$TMP/ca.pem" \
  -subj "/CN=dream-phase05-ca" -days 2 >/dev/null 2>&1 || fail "CA gen failed"
openssl req -newkey rsa:2048 -nodes -keyout "$TMP/leaf.key" -out "$TMP/leaf.csr" \
  -subj "/CN=localhost" >/dev/null 2>&1 || fail "leaf CSR failed"
cat > "$TMP/san.ext" <<EOF
subjectAltName = DNS:localhost, IP:127.0.0.1
EOF
openssl x509 -req -in "$TMP/leaf.csr" -CA "$TMP/ca.pem" -CAkey "$TMP/ca.key" \
  -CAcreateserial -out "$TMP/leaf.pem" -days 2 -extfile "$TMP/san.ext" >/dev/null 2>&1 \
  || fail "leaf sign failed"
CA="$TMP/ca.pem"; CERT="$TMP/leaf.pem"; KEY="$TMP/leaf.key"

free_port() { python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1]);s.close()'; }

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
      {secret_key_base, <<"acceptance-phase05-secret-not-for-production-padding-padding-padding">>},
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

# Sample the attribution shim against the pinned OTP for WINDOW_MS, echoing its
# JSON line. The shim is pure OTP (erlang:statistics/*), so running it under the
# SAME mise OTP captures the in-VM counter deltas during the load window. We run
# the shim as a SEPARATE node aligned with the load window (a node-side -eval
# into the live daemon is the production path; the standalone node here gives a
# host-VM baseline the doc records alongside, since this is the portable
# counter surface, identical on both VMs).
sample_attribution() {
  local window_ms="$1" label="$2" out="$3"
  mise exec -- escript "$ATTR_ESCRIPT" "$window_ms" "$label" > "$out" 2>/dev/null || true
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
echo " Phase-0.5 AGGREGATE application perf gate -- DREAM vs C BEAM"
echo "================================================================"
echo "  app     : dream_acceptance (real TLS WS + HTTP /api/work; mixed basket)"
echo "  DREAM   : $DREAM_BIN (shipped flip-ON)"
echo "  C BEAM  : mise OTP ${OTP_REL:-?} (29.0.1 pinned)"
echo "  host    : $(uname -sm), $(nproc) CPUs"
echo "  basket  : weights=$MIX_WEIGHTS seed=$MIX_SEED  (pingpong/saturation/fanout/presence/http)"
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

  # ---- LEG A: DREAM daemon at +S N ----
  DREAM_PORT="$(free_port)"
  DREAM_SYS="$PASS_DIR/dream-sys.config"; write_sys_config "$DREAM_PORT" "$DREAM_SYS"
  DREAM_TOML="$PASS_DIR/dream.toml"; write_dream_toml "$DREAM_TOML"
  note "booting DREAM daemon (+S $N) on HTTPS port $DREAM_PORT ..."
  guard_run "$PASS_DIR/dream.log" \
    "${PERF_PREFIX[@]}" "$DREAM_BIN" daemon --config "$DREAM_TOML" --sys-config "$DREAM_SYS" \
    -- +S "$N"
  DREAM_PID="$GUARD_PID"
  if ! wait_port "$DREAM_PORT" 90 "$DREAM_PID"; then
    note "DREAM (+S$N) did not come up; last log lines:"; tail -20 "$PASS_DIR/dream.log" >&2
    OVERALL=1; kill -KILL "$DREAM_PID" 2>/dev/null; DREAM_PID=""; continue
  fi
  sleep 2  # warm-up: first-request autoloads settle before timing.
  note "DREAM up; driving mixed basket + attribution ..."
  sample_attribution "$DURATION_MS" "dream-s$N" "$PASS_DIR/dream-attr.json" &
  ATTR_PID=$!
  run_mixed_against "$DREAM_PORT" "$PASS_DIR/dream-mixed.txt"
  wait "$ATTR_PID" 2>/dev/null || true
  kill -TERM "$DREAM_PID" 2>/dev/null; wait "$DREAM_PID" 2>/dev/null; DREAM_PID=""

  # ---- LEG B: C BEAM (erl) at +S N, same ebins + sys.config ----
  CBEAM_PORT="$(free_port)"
  CBEAM_SYS="$PASS_DIR/cbeam-sys.config"; write_sys_config "$CBEAM_PORT" "$CBEAM_SYS"
  CBEAM_SYS_BASE="${CBEAM_SYS%.config}"  # erl wants the path WITHOUT .config
  note "booting C BEAM (erl +S $N) on HTTPS port $CBEAM_PORT ..."
  guard_run "$PASS_DIR/cbeam.log" \
    mise exec -- erl -noshell +S "$N" "${PA_ARGS[@]}" -config "$CBEAM_SYS_BASE" \
    -eval 'application:ensure_all_started(dream_acceptance), io:format("dream_acceptance started~n").'
  CBEAM_PID="$GUARD_PID"
  if ! wait_port "$CBEAM_PORT" 90 "$CBEAM_PID"; then
    note "C BEAM (+S$N) did not come up; last log lines:"; tail -20 "$PASS_DIR/cbeam.log" >&2
    OVERALL=1; kill -KILL "$CBEAM_PID" 2>/dev/null; CBEAM_PID=""; continue
  fi
  sleep 2
  note "C BEAM up; driving mixed basket + attribution ..."
  sample_attribution "$DURATION_MS" "cbeam-s$N" "$PASS_DIR/cbeam-attr.json" &
  ATTR_PID=$!
  run_mixed_against "$CBEAM_PORT" "$PASS_DIR/cbeam-mixed.txt"
  wait "$ATTR_PID" 2>/dev/null || true
  kill -TERM "$CBEAM_PID" 2>/dev/null; wait "$CBEAM_PID" 2>/dev/null; CBEAM_PID=""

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
    if name not in d or name not in c:
        # A class drew zero clients on one leg, or a leg failed to record it.
        # Emit it as a degenerate (inf-ratio) class so the verdict fails LOUD
        # rather than silently dropping a class from the basket.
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

  # Attribution table for this pass.
  echo "  attribution (in-VM counters over the load window, DREAM vs C BEAM):"
  python3 - "$PASS_DIR/dream-attr.json" "$PASS_DIR/cbeam-attr.json" "$N" <<'PY'
import sys, json
def load(p):
    try:
        with open(p) as f:
            return json.loads(f.read().strip())
    except Exception:
        return {}
d, c = load(sys.argv[1]), load(sys.argv[2])
fields = [("reductions","reductions (dispatch residual)"),
          ("gc_count","gc collections"),
          ("gc_words","gc words reclaimed"),
          ("sched_util","scheduler utilisation"),
          ("schedulers","schedulers seen")]
print(f"    {'counter':<32}{'DREAM':>16}{'C BEAM':>16}")
for key, label in fields:
    dv = d.get(key, "-"); cv = c.get(key, "-")
    dvs = f"{dv:.4f}" if isinstance(dv, float) else str(dv)
    cvs = f"{cv:.4f}" if isinstance(cv, float) else str(cv)
    print(f"    {label:<32}{dvs:>16}{cvs:>16}")
print("    (reductions-residual ~ dispatch+mailbox; gc_* ~ GC; sched_util ~ scheduler.")
print("     Portable erlang:statistics counters, identical call shape on both VMs.)")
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
echo "  Convention: lower r_c is better; saturation=throughput (CBEAM/DREAM),"
echo "    rest=p99 latency (DREAM/CBEAM). GATE = the +S$GATE_N pass."
echo "  +S{4,32} passes are REPORTED scaling; they do NOT change the verdict"
echo "  (R6 socket-migration is the scheduler lever -- dreamvm-sched.md)."
echo
if [ "$OVERALL" -eq 0 ]; then
  echo "  OVERALL: PASS (the +S$GATE_N gate met all 3 conditions)"
else
  echo "  OVERALL: FAIL (the +S$GATE_N gate breached a condition; see the per-class table)"
fi
echo "================================================================"
exit "$OVERALL"
