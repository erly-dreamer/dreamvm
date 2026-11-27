#!/usr/bin/env bash
#
# perf-phoenix-liveview-load.sh -- Workload class 1 (Phoenix LiveView under
# load) perf rig: DREAM vs C BEAM on the real application message path.
#
# WHAT THIS IS
#   The Class-1 Phoenix-LiveView-under-load rig. ADR 0018 establishes that the REAL
#   v0.6 perf gate is the application workloads (Phoenix LiveView, dist
#   throughput, cold start), NOT the compute microbenches (fib is the
#   structural switch-interpreter dispatch floor). This rig measures that gate
#   on the slice that runs on a headless box: the server-side Phoenix.Channel
#   ping/pong round-trip under N concurrent TLS WebSocket clients.
#
#   It boots the SAME compiled `dream_acceptance` Phoenix app (the acceptance
#   suite's app, already proven byte-correct on both VMs) on:
#     (a) DREAM: the assembled Phoenix application host.
#     (b) C BEAM  -- the mise-pinned OTP 29.0.1 `erl`, same ebins on the code
#                    path, same HTTPS sys.config, `application:ensure_all_started`.
#   then drives identical load against each via the `ws-load-client` binary and
#   computes the DREAM/C-BEAM ratio per metric, verdicting against 1.5x.
#
# WHAT IT MEASURES (and what it does NOT -- honest scope)
#   The rig runs one or more MODES (env `MODE`, default `all`), each driving a
#   distinct Class-1 sub-workload against BOTH VMs and verdicting its ratio:
#
#     pingpong   -- synchronous Phoenix.Channel ping/pong round-trip under N
#                   concurrent clients. The Class-1 floor (the original mode).
#                   ratio = C-BEAM/DREAM throughput, DREAM/C-BEAM latency.
#     saturation -- concurrent-in-flight ping/pong (pipeline depth > 1 per
#                   client) -- the absolute throughput knee, a sharper picture
#                   than the one-at-a-time synchronous pattern.
#     fanout     -- PubSub broadcast fan-out: M subscriber LiveViews on one
#                   topic, one publisher fires K bumps, every subscriber
#                   re-renders + pushes a diff (1 publish -> M deliveries). The
#                   message-amplification path. ratio = C-BEAM/DREAM
#                   deliveries/s, DREAM/C-BEAM fan-out latency.
#     presence   -- Presence join/leave churn: LVs join/leave a topic, each
#                   track/untrack emits a presence_diff an observer LV times.
#
#   All modes drive the SAME compiled acceptance Phoenix app, the same .beam
#   modules proven byte-correct by tests/cluster.rs + tests/channels.rs. The
#   fan-out + presence modes measure single-node throughput of the SAME
#   broadcast->N-subscriber + Presence.track->presence_diff paths that
#   pubsub_broadcast_crosses_nodes / presence_diff_crosses_nodes prove
#   correct cross-node (the inter-node hop is elided; the amplification work is
#   identical -- labelled honestly as single-node).
#   DOES NOT MEASURE: browser render time, LiveView diff computation in a real
#   browser. The channel ping/pong is the FLOOR of the LiveView-event server
#   path; the fan-out mode drives the real LiveView mount + re-render + diff
#   path over the wire (the heavier server-side path), single-node.
#
# CONVENTION (matches the other rigs + the readiness-audit Gate-2 table)
#   ratio = C-BEAM-metric / DREAM-metric for throughput (>=1 means DREAM slower;
#   <=1.5 PASSES), and DREAM-latency / C-BEAM-latency for latency (>=1 means
#   DREAM slower; <=1.5 PASSES). Lower is better in both; >1.5 = FAIL.
#
# USAGE
#   scripts/perf-phoenix-liveview-load.sh                 # all modes
#   MODE=fanout scripts/perf-phoenix-liveview-load.sh     # one mode
#   MODE="pingpong saturation" scripts/perf-phoenix-liveview-load.sh
#   CLIENTS=32 DURATION_MS=8000 scripts/perf-phoenix-liveview-load.sh
#   DREAMVM_BIN=/path/to/dreamvm-cli scripts/perf-phoenix-liveview-load.sh
#
# ENV OVERRIDES
#   MODE         space-separated list of modes, "default" (pingpong saturation
#                -- the two robust in sequence), or "all" (every mode in one
#                daemon). For a VALID DREAM fanout/presence number run those
#                STANDALONE against a fresh daemon (MODE=fanout / MODE=presence):
#                on DREAM their burst must beat the ~1.5s Tracker-heartbeat-crash
#                window, which a preceding load mode would blow. Default:
#                "default".
#   CLIENTS      concurrent WS clients / fan-out subscribers (default 16).
#   DURATION_MS  load duration per VM, ms (default 5000).
#   PIPELINE     in-flight requests/client for saturation mode (default 8).
#   ROUNDTRIPS_PER_CLIENT
#                positive fixed completion count for saturation mode. When set,
#                both VMs execute identical request work and DURATION_MS does
#                not stop the saturation leg. Intended for counter attribution.
#   BUMPS        broadcasts the publisher fires in fanout mode (default 50).
#   CHURNS       join/leave cycles in presence mode (default 30).
#   SCHEDULERS   `+S N` for BOTH VMs -- the MATCHED BEAM-scheduler count. Unset
#                (default) lets each VM use its own default, which is a confound:
#                OTP erl defaults to ncpu (32 here), the DREAM daemon defaults to
#                1. Set SCHEDULERS=32 for the fair full-parallelism gate, or
#                SCHEDULERS=1 to isolate per-message dispatch cost (both
#                single-threaded). The header below records the value used.
#   DREAMVM_BIN    assembled Phoenix executable path (default: auto-built).
#   DREAMVM_PERF_RUNTIME_JSON
#                absolute output path for a stopped-run scheduler, message,
#                GC, and code-service report. Requires saturation-only fixed
#                work and matched +S;
#                the script builds the observer feature when DREAMVM_BIN is not
#                supplied and validates the completed JSON before accepting it.
#   KEEP_TMP     if set, leave the temp dir for inspection.
#
# EXIT STATUS
#   0  both legs ran and ALL measured ratios are within the 1.5x bar.
#   1  build failed, a leg could not boot, or a ratio breached 1.5x.
#
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

CLIENTS="${CLIENTS:-16}"
DURATION_MS="${DURATION_MS:-5000}"
PIPELINE="${PIPELINE:-8}"
ROUNDTRIPS_PER_CLIENT="${ROUNDTRIPS_PER_CLIENT:-}"
RUNTIME_OBSERVATION_JSON="${DREAMVM_PERF_RUNTIME_JSON:-}"
BUMPS="${BUMPS:-50}"
CHURNS="${CHURNS:-30}"
# SCHEDULERS -- `+S N` for BOTH VMs, so the comparison is at a MATCHED scheduler
# (BEAM-scheduler) count. Unset (the default) lets each VM use its OWN default,
# which is APPLES-TO-ORANGES: OTP `erl` defaults `+S` to the logical-core count
# (32 on this host) while the DREAM daemon defaults to 1 (daemon_cmd/resources.rs). That
# default mismatch was a confound in the first saturation run -- DREAM on 1
# scheduler vs C BEAM on 32. For a FAIR throughput comparison set SCHEDULERS:
#   SCHEDULERS=32 ... # both at full default-parallelism (the honest gate)
#   SCHEDULERS=1  ... # both single-threaded (isolates per-message dispatch cost)
SCHEDULERS="${SCHEDULERS:-}"
# Default modes: pingpong + saturation + fanout. `presence` is NOT in the
# default set -- it is a real driver, but on DREAM it currently hits a
# Phoenix.Tracker heartbeat crash (a map-comprehension interp bug, see the perf
# doc), so it is opt-in (`MODE=presence`) until that bug is fixed. `MODE=all`
# adds it explicitly for when the fix lands.
# The `default` combined set is pingpong + saturation (both robust in sequence).
# `fanout` is NOT in the default set: on DREAM its burst must finish inside the
# ~1.5s Presence-heartbeat window before the Tracker map-comprehension bug fires
# (see the perf doc), and any preceding 5s load mode leaves the daemon loaded
# enough to miss that window. For a VALID DREAM fanout number, run it STANDALONE
# against a fresh daemon: `MODE=fanout CLIENTS=8 scripts/perf-...`. `presence` is
# likewise opt-in (it hits the same Tracker bug head-on). `MODE=all` runs every
# mode in one daemon (fanout/presence numbers then unreliable on DREAM -- use
# standalone for those).
MODE="${MODE:-default}"
case "$MODE" in
  default) MODES="pingpong saturation" ;;
  all)     MODES="pingpong saturation fanout presence" ;;
  *)       MODES="$MODE" ;;
esac

fail() { echo "perf-liveview-load: $*" >&2; exit 1; }
note() { echo "perf-liveview-load: $*" >&2; }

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

if [ -n "$ROUNDTRIPS_PER_CLIENT" ]; then
  case "$ROUNDTRIPS_PER_CLIENT" in
    *[!0-9]*|0) fail "ROUNDTRIPS_PER_CLIENT must be a positive integer" ;;
  esac
  case "$CLIENTS" in
    *[!0-9]*|0) fail "CLIENTS must be a positive integer for fixed-work saturation" ;;
  esac
fi
if [ -n "$RUNTIME_OBSERVATION_JSON" ]; then
  case "$RUNTIME_OBSERVATION_JSON" in
    /*) ;;
    *) fail "DREAMVM_PERF_RUNTIME_JSON must be an absolute path" ;;
  esac
  [ "$MODES" = saturation ] \
    || fail "runtime observation requires MODE=saturation"
  [ -n "$ROUNDTRIPS_PER_CLIENT" ] \
    || fail "runtime observation requires ROUNDTRIPS_PER_CLIENT"
  [ -n "$SCHEDULERS" ] \
    || fail "runtime observation requires a matched SCHEDULERS value"
  case "$SCHEDULERS" in
    *[!0-9]*|0) fail "runtime observation requires a positive integer SCHEDULERS value" ;;
  esac
fi

# ---------------------------------------------------------------------------
# Tooling preflight.
# ---------------------------------------------------------------------------
command -v mise   >/dev/null 2>&1 || fail "mise not found (needed for the pinned erl/elixir)"
command -v cargo  >/dev/null 2>&1 || fail "cargo not found"
command -v openssl >/dev/null 2>&1 || fail "openssl not found (needed to mint the HTTPS certs)"
mise exec -- erl -version >/dev/null 2>&1 || fail "mise erl not runnable; run 'mise install'"

OTP_REL="$(mise exec -- erl -noshell -eval \
  'io:format("~s",[erlang:system_info(otp_release)]), halt().' 2>/dev/null)"

# ---------------------------------------------------------------------------
# Build: assembled Phoenix host + the ws-load-client driver. The Phoenix
# application supervises Rust-native process types, so the stock executable is
# not a valid host for this workload.
# ---------------------------------------------------------------------------
TARGET_DIR="$(cd "$ROOT" && cargo metadata --no-deps --format-version 1 2>/dev/null \
  | python3 -c "import json,sys; print(json.load(sys.stdin)['target_directory'])")"

if [ -n "${DREAMVM_BIN:-}" ]; then
  [ -x "$DREAMVM_BIN" ] || fail "DREAMVM_BIN not executable: $DREAMVM_BIN"
else
  note "building assembled Phoenix host..."
  CLI_FEATURE_ARGS=()
  [ -n "$RUNTIME_OBSERVATION_JSON" ] && CLI_FEATURE_ARGS=(--features test-observability)
  ( cd "$ROOT" && cargo build --release -p dreamvm-cli "${CLI_FEATURE_ARGS[@]}" ) >&2 \
    || fail "release build of dreamvm-cli failed"
  "$TARGET_DIR/release/dreamvm" build \
    --manifest "$ROOT/acceptance/phoenix-dev.dreamvm.toml" \
    --locked --output "$TARGET_DIR/release/dreamvm-phoenix-dev" >&2 \
    || fail "assembled Phoenix build failed"
  DREAMVM_BIN="$TARGET_DIR/release/dreamvm-phoenix-dev"
  [ -x "$DREAMVM_BIN" ] || fail "assembled Phoenix executable not found: $DREAMVM_BIN"
fi

note "building release ws-load-client..."
( cd "$ROOT" && cargo build --release -p dreamvm-acceptance --bin ws-load-client ) >&2 \
  || fail "release build of ws-load-client failed"
LOAD_BIN="$TARGET_DIR/release/ws-load-client"
[ -x "$LOAD_BIN" ] || fail "ws-load-client not found at $LOAD_BIN"

# ---------------------------------------------------------------------------
# Acceptance ebins: the compiled Phoenix app + its deps, plus OTP + Elixir
# stdlib ebins. Mirrors `acceptance_ebins()` in the test harness.
# ---------------------------------------------------------------------------
PHX_LIB="$ROOT/acceptance/phoenix_app/_build/prod/lib"
[ -d "$PHX_LIB" ] || fail "acceptance ebins not built. Run: just acceptance-fixtures"

# Resolve the pinned installs through mise (see perf-subsystems.sh); a
# hardcoded version path survives an OTP or Elixir bump and silently mixes
# stale stdlib ebins into the run. Resolved from $ROOT because, unlike the
# other perf rigs, this script does not cd there and `mise where` reads the
# pin of its own working directory.
MISE_OTP="$(cd "$ROOT" && mise where erlang 2>/dev/null)"
MISE_ELIXIR="$(cd "$ROOT" && mise where elixir 2>/dev/null)"
[ -n "$MISE_OTP" ]    || fail "pinned mise erlang not found; run 'mise install'"
[ -n "$MISE_ELIXIR" ] || fail "pinned mise elixir not found; run 'mise install'"
OTP_LIB="$MISE_OTP/lib"
ELIXIR_LIB="$MISE_ELIXIR/lib"
[ -d "$OTP_LIB" ]    || fail "OTP lib dir missing: $OTP_LIB"
[ -d "$ELIXIR_LIB" ] || fail "Elixir lib dir missing: $ELIXIR_LIB"

# Collect every <app>/ebin dir under the three roots.
collect_ebins() {
  local root="$1"
  find "$root" -mindepth 2 -maxdepth 2 -type d -name ebin 2>/dev/null
}
EBIN_DIRS=()
while IFS= read -r d; do EBIN_DIRS+=("$d"); done < <(collect_ebins "$OTP_LIB")
while IFS= read -r d; do EBIN_DIRS+=("$d"); done < <(collect_ebins "$ELIXIR_LIB")
while IFS= read -r d; do EBIN_DIRS+=("$d"); done < <(collect_ebins "$PHX_LIB")
[ "${#EBIN_DIRS[@]}" -gt 0 ] || fail "no ebin dirs discovered"

# ---------------------------------------------------------------------------
# Temp workspace + HTTPS PKI (a self-signed CA + a localhost leaf the client
# trusts). The client presents the same leaf (the app does not require mTLS on
# the HTTPS listener, but the ws-load-client always offers a client cert).
# ---------------------------------------------------------------------------
TMP="$(mktemp -d "${TMPDIR:-/tmp}/dream-liveview-load.XXXXXX")"
cleanup() {
  [ -n "${DREAM_PID:-}" ] && kill -TERM "$DREAM_PID" 2>/dev/null
  [ -n "${CBEAM_PID:-}" ] && kill -TERM "$CBEAM_PID" 2>/dev/null
  sleep 0.3
  [ -n "${DREAM_PID:-}" ] && kill -KILL "$DREAM_PID" 2>/dev/null
  [ -n "${CBEAM_PID:-}" ] && kill -KILL "$CBEAM_PID" 2>/dev/null
  if [ -z "${KEEP_TMP:-}" ]; then rm -rf "$TMP"; fi
}
trap cleanup EXIT

note "minting HTTPS PKI in $TMP ..."
# CA.
openssl req -x509 -newkey rsa:2048 -nodes -keyout "$TMP/ca.key" -out "$TMP/ca.pem" \
  -subj "/CN=dream-load-ca" -days 2 >/dev/null 2>&1 || fail "CA gen failed"
# Leaf CSR + SAN cert signed by the CA.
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

# ---------------------------------------------------------------------------
# sys.config shared by both VMs: server:true, HTTPS-only on $PORT, the leaf
# cert/key, the acceptance PubSub server. Identical Erlang term form, so both
# VMs boot the app the same way (BEAM-compat: same input, same behaviour).
# ---------------------------------------------------------------------------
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
      {secret_key_base, <<"acceptance-load-rig-secret-not-for-production-padding-padding-padding">>},
      {pubsub_server, 'Elixir.DreamAcceptance.PubSub'},
      {live_view, [{signing_salt, <<"acceptance">>}]},
      {url, [{host, <<"localhost">>}]}
    ]}
  ]}
].
EOF
}

# ---------------------------------------------------------------------------
# Wait until a TCP port accepts a connection, or time out (s).
# ---------------------------------------------------------------------------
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

# Run the load client for one mode against one port, echo its JSON result line.
# Per-mode flags layered on the shared connection args.
run_client_mode() {
  local mode="$1" port="$2"
  local fixed_args=()
  if [ "$mode" = saturation ] && [ -n "$ROUNDTRIPS_PER_CLIENT" ]; then
    fixed_args=(--roundtrips-per-client "$ROUNDTRIPS_PER_CLIENT")
  fi
  "$LOAD_BIN" --mode "$mode" --port "$port" --ca "$CA" --cert "$CERT" --key "$KEY" \
    --clients "$CLIENTS" --duration-ms "$DURATION_MS" \
    --pipeline "$PIPELINE" "${fixed_args[@]}" --bumps "$BUMPS" --churns "$CHURNS" \
    2> >(sed 's/^/    /' >&2)
}

# Run every selected mode against one already-running endpoint, writing each
# mode's JSON to "$dir/<mode>.json".
run_all_modes() {
  local port="$1" dir="$2"
  for m in $MODES; do
    note "  mode=$m ..."
    local json
    json="$(run_client_mode "$m" "$port")"
    [ -n "$json" ] || fail "$m: load client produced no JSON on port $port"
    if [ "$m" = saturation ] && [ -n "$ROUNDTRIPS_PER_CLIENT" ]; then
      if ! JSON_PAYLOAD="$json" python3 - "$CLIENTS" "$ROUNDTRIPS_PER_CLIENT" <<'PY'
import json
import os
import sys

payload = json.loads(os.environ["JSON_PAYLOAD"])
clients = int(sys.argv[1])
per_client = int(sys.argv[2])
expected = clients * per_client
if (
    payload.get("work_limit") != "fixed"
    or payload.get("roundtrips_per_client") != per_client
    or payload.get("roundtrips") != expected
    or payload.get("errors") != 0
):
    raise SystemExit(1)
PY
      then
        fail "saturation: fixed-work result was incomplete on port $port"
      fi
    fi
    echo "$json" > "$dir/$m.json"
    echo "    $m: $json" >&2
  done
}

json_field() { python3 -c "import json,sys; print(json.load(sys.stdin)['$1'])"; }

# ===========================================================================
# LEG A: DREAM daemon.
# ===========================================================================
DREAM_PORT="$(free_port)"
DREAM_SYS="$TMP/dream-sys.config"
write_sys_config "$DREAM_PORT" "$DREAM_SYS"

# dist-less dreamvm.toml: just the code paths + start_apps (mirrors the harness's
# no-dist single-daemon shape -- the simplest representative serving shape).
DREAM_TOML="$TMP/dreamvm.toml"
{
  echo "[project]"
  printf 'code_paths = ['
  first=1
  for d in "${EBIN_DIRS[@]}"; do
    if [ "$first" -eq 1 ]; then first=0; else printf ', '; fi
    printf '"%s"' "$d"
  done
  printf ']\n'
  echo 'start_apps = ["dream_acceptance"]'
} > "$DREAM_TOML"

note "booting DREAM daemon on HTTPS port $DREAM_PORT ..."
# `+S N` (after `--`) sets the DREAM BEAM-scheduler thread count; parses into
# vm_flags.schedulers -> config.scheduler.scheduler_count -> the N-thread
# SchedulerSet (daemon_cmd/serve.rs). Omitted -> the daemon default (1 scheduler).
DREAM_S_ARGS=()
[ -n "$SCHEDULERS" ] && DREAM_S_ARGS=( -- +S "$SCHEDULERS" )
if [ -n "$RUNTIME_OBSERVATION_JSON" ]; then
  rm -f -- "$RUNTIME_OBSERVATION_JSON"
fi
DREAM_OBSERVATION_ENV=()
[ -n "$RUNTIME_OBSERVATION_JSON" ] \
  && DREAM_OBSERVATION_ENV=("DREAMVM_PERF_RUNTIME_JSON=$RUNTIME_OBSERVATION_JSON")
env "${DREAM_OBSERVATION_ENV[@]}" \
  "$DREAMVM_BIN" daemon --config "$DREAM_TOML" --sys-config "$DREAM_SYS" \
  "${DREAM_S_ARGS[@]}" \
  > "$TMP/dream.log" 2>&1 &
DREAM_PID=$!
if ! wait_port "$DREAM_PORT" 60 "$DREAM_PID"; then
  note "DREAM endpoint did not come up; last log lines:"
  tail -20 "$TMP/dream.log" >&2
  fail "DREAM leg failed to boot"
fi
# Warm-up: let the first-request module autoloads settle before timing. The LV
# modes (fanout/presence) also need the LiveView dependency closure (Static,
# Plug.Crypto) autoloaded; the first GET / warms it, so do one warm GET here.
sleep 2
DREAM_DIR="$TMP/dream-results"; mkdir -p "$DREAM_DIR"
note "DREAM up; running modes [$MODES] ($CLIENTS clients, ${DURATION_MS}ms)..."
run_all_modes "$DREAM_PORT" "$DREAM_DIR"
stop_daemon_bounded "$DREAM_PID" 30 "$TMP/dream.log"
DREAM_EXIT=$?
DREAM_PID=""
if [ -n "$RUNTIME_OBSERVATION_JSON" ]; then
  if [ "$DREAM_EXIT" -ne 0 ]; then
    tail -20 "$TMP/dream.log" >&2
    fail "observer-enabled DREAM daemon exited with status $DREAM_EXIT"
  fi
  python3 - "$RUNTIME_OBSERVATION_JSON" "$SCHEDULERS" <<'PY' \
    || fail "DREAM runtime observation is missing or invalid"
import copy
import json
import pathlib
import sys

expected_schedulers = int(sys.argv[2])
expected_work = {
    "useful_process_slots",
    "normal_process_slots",
    "park_attempts",
    "cross_home_process_signals",
}
expected_message = {
    "local_delivery_attempts",
    "resident_admissions",
    "transfer_handoffs",
    "dead_target_drops",
    "mailbox_enqueues",
    "io_reply_intercepts",
    "wake_eligible_mailbox_enqueues",
    "mailbox_target_states",
    "payload_copy_operations",
    "token_label_copy_operations",
    "off_heap_detach_operations",
    "alias_stage_attempts",
    "alias_resident_stages",
    "alias_transfer_stages",
    "alias_dead_drops",
    "alias_signal_detach_operations",
    "alias_signal_detach_words",
    "alias_receiver_revalidations",
    "alias_conversions",
    "alias_conversion_drops",
    "alias_conversion_copy_operations",
    "alias_conversion_copy_words",
    "monitor_setups",
    "demonitor_operations",
    "alias_registrations",
    "alias_removals",
    "receive_timer_arms",
    "receive_timer_cancellations",
    "selective_receive_scans",
    "selective_receive_scan_hits",
    "selective_receive_removals",
}
expected_states = {
    "created",
    "runnable",
    "running",
    "waiting",
    "trap_waiting_mailbox",
    "trap_waiting_other",
    "hibernated",
    "suspended",
    "exiting",
    "exited",
}
expected_gc = {
    "minor_requests",
    "major_requests",
    "hibernate_requests",
    "minor_escalations",
    "minor_passes",
    "major_full_sweep_passes",
    "root_slots_presented",
    "young_kept_words",
    "young_dropped_words",
    "old_kept_words",
    "old_dropped_words",
    "minor_promoted_words",
    "major_evacuated_words",
}
expected_socket = {
    "bytes_to_charlist_invocations",
    "bytes_to_charlist_input_bytes",
    "list_cells_constructed",
    "binary_payload_list_prefix_branches",
    "binary_payload_proper_list_branches",
}
expected_trap_result = {
    "certified_local_adoptions",
    "home_copy_operations",
    "home_copy_words",
}
expected_running_process_gc_roots = {
    "running_process_collections",
    "x_register_root_slots",
    "y_stack_root_slots",
    "other_root_slots",
    "running_process_root_slots",
    "max_x_register_extent",
    "max_y_stack_extent",
}
expected_map_site = {
    "backend",
    "operation",
    "source",
    "attempts",
    "outcomes",
    "source_entries",
    "max_source_entries",
    "update_pairs",
    "max_update_pairs",
    "source_size_buckets",
    "scratch_allocations",
    "scratch_requested_payload_bytes",
    "output_builder_buffers",
    "output_builder_requested_payload_bytes",
    "logical_source_entry_clones",
}
expected_code_service = {
    "saturated",
    "terminals_conserve",
    "synchronous_fallbacks",
    "operations",
}
expected_code_operation = {
    "operation",
    "submissions",
    "serialized_claims",
    "concurrent_query_claims",
    "terminals",
    "requested_modules",
    "max_requested_module_batch",
    "prepared_modules",
    "max_prepared_module_batch",
    "preparation_failures",
    "worker_starts",
    "worker_completions",
    "worker_panics",
    "queue_wait_ns",
    "max_queue_wait_ns",
    "preparation_ns",
    "max_preparation_ns",
    "apply_ns",
    "max_apply_ns",
    "whole_operation_ns",
    "max_whole_operation_ns",
    "code_server_lock_acquisitions",
    "code_server_lock_wait_ns",
    "max_code_server_lock_wait_ns",
}
expected_map_backends = ("interpreter", "native")
expected_map_operations = ("assoc", "exact")
expected_map_sources = ("flat", "hamt", "non_map")
expected_map_rows = tuple(
    (backend, operation, source)
    for backend in expected_map_backends
    for operation in expected_map_operations
    for source in expected_map_sources
)
expected_map_outcomes = {
    "completed",
    "deoptimized",
    "failed",
    "aborted",
}
expected_map_size_buckets = {
    "0",
    "1",
    "2_4",
    "5_8",
    "9_16",
    "17_31",
    "32",
    "33_64",
    "65_256",
    "257_1024",
    "1025_plus",
}
expected_code_fallbacks = {
    "invalid_code_arguments",
    "code_service_unavailable",
    "caller_unavailable",
    "finish_loading_compatibility",
}
expected_code_operations = (
    "ensure_loaded",
    "ensure_modules_loaded",
    "load_file",
    "load_abs",
    "load_binary",
    "atomic_load",
    "finish_loading",
    "all_available",
    "module_status_all",
    "module_status_one",
    "module_status_many",
    "modified_modules",
    "stick_dir",
    "add_path",
    "replace_path",
    "which",
    "where_is_file",
    "release_install_check",
)
expected_code_terminals = {
    "reply",
    "reply_dropped",
    "cancelled_queued",
    "cancelled_active",
    "query_worker_spawn_failed",
}


def nonnegative_ints(values):
    return all(type(value) is int and value >= 0 for value in values)


def valid_map_updates(report):
    if not isinstance(report, dict) or set(report) != {"sites"}:
        return False
    sites = report.get("sites")
    if not isinstance(sites, list) or len(sites) != len(expected_map_rows):
        return False
    for expected_row, site in zip(expected_map_rows, sites):
        if not isinstance(site, dict) or set(site) != expected_map_site:
            return False
        row = tuple(site.get(name) for name in ("backend", "operation", "source"))
        if row != expected_row:
            return False
        outcomes = site.get("outcomes")
        buckets = site.get("source_size_buckets")
        scalar_names = expected_map_site - {
            "backend", "operation", "source", "outcomes", "source_size_buckets"
        }
        if (
            not isinstance(outcomes, dict)
            or set(outcomes) != expected_map_outcomes
            or not isinstance(buckets, dict)
            or set(buckets) != expected_map_size_buckets
            or not nonnegative_ints(outcomes.values())
            or not nonnegative_ints(buckets.values())
            or not nonnegative_ints(site.get(name) for name in scalar_names)
            or site.get("attempts") != sum(outcomes.values())
            or site.get("attempts") != sum(buckets.values())
            or site.get("logical_source_entry_clones", -1)
            > site.get("source_entries", -1)
        ):
            return False
        if row[2] == "non_map" and (
            site.get("source_entries") != 0
            or site.get("max_source_entries") != 0
        ):
            return False
    return True


def valid_code_service(report):
    if not isinstance(report, dict) or set(report) != expected_code_service:
        return False
    if (
        report.get("saturated") is not False
        or report.get("terminals_conserve") is not True
    ):
        return False
    fallbacks = report.get("synchronous_fallbacks")
    operations = report.get("operations")
    if (
        not isinstance(fallbacks, dict)
        or set(fallbacks) != expected_code_fallbacks
        or not nonnegative_ints(fallbacks.values())
        or not isinstance(operations, list)
        or len(operations) != len(expected_code_operations)
    ):
        return False
    for expected_operation, operation in zip(expected_code_operations, operations):
        if (
            not isinstance(operation, dict)
            or set(operation) != expected_code_operation
        ):
            return False
        if operation.get("operation") != expected_operation:
            return False
        terminals = operation.get("terminals")
        scalar_names = expected_code_operation - {"operation", "terminals"}
        if (
            not isinstance(terminals, dict)
            or set(terminals) != expected_code_terminals
            or not nonnegative_ints(terminals.values())
            or not nonnegative_ints(operation.get(name) for name in scalar_names)
            or operation.get("submissions") != sum(terminals.values())
        ):
            return False
    return True


def valid_observation(work, message, gc, socket, trap_result, gc_roots, maps):
    local_states = (
        message.get("mailbox_target_states")
        if isinstance(message, dict)
        else None
    )
    return (
        isinstance(work, dict)
        and set(work) == expected_work
        and isinstance(message, dict)
        and set(message) == expected_message
        and isinstance(local_states, dict)
        and set(local_states) == expected_states
        and isinstance(gc, dict)
        and set(gc) == expected_gc
        and isinstance(socket, dict)
        and set(socket) == expected_socket
        and isinstance(trap_result, dict)
        and set(trap_result) == expected_trap_result
        and isinstance(gc_roots, dict)
        and set(gc_roots) == expected_running_process_gc_roots
        and nonnegative_ints(work.values())
        and nonnegative_ints(
            value for name, value in message.items()
            if name != "mailbox_target_states"
        )
        and nonnegative_ints(local_states.values())
        and nonnegative_ints(gc.values())
        and nonnegative_ints(socket.values())
        and nonnegative_ints(trap_result.values())
        and nonnegative_ints(gc_roots.values())
        and work.get("useful_process_slots")
        == work.get("normal_process_slots", -1)
        and message.get("local_delivery_attempts")
        == message.get("resident_admissions", -1)
           + message.get("transfer_handoffs", -1)
           + message.get("dead_target_drops", -1)
        and message.get("mailbox_enqueues") == sum(local_states.values())
        and message.get("alias_stage_attempts")
        == message.get("alias_resident_stages", -1)
           + message.get("alias_transfer_stages", -1)
           + message.get("alias_dead_drops", -1)
        and message.get("alias_receiver_revalidations")
        == message.get("alias_conversions", -1)
           + message.get("alias_conversion_drops", -1)
        and message.get("alias_conversions")
        == message.get("alias_conversion_copy_operations", -1)
        and message.get("selective_receive_scan_hits", -1)
        <= message.get("selective_receive_scans", -1)
        and message.get("selective_receive_removals", -1)
        <= message.get("selective_receive_scan_hits", -1)
        and gc.get("minor_requests")
        == gc.get("minor_passes", -1) + gc.get("minor_escalations", -1)
        and gc.get("major_full_sweep_passes")
        == gc.get("major_requests", -1)
           + gc.get("hibernate_requests", -1)
           + gc.get("minor_escalations", -1)
        and gc.get("young_kept_words", -1) + gc.get("old_kept_words", -1)
        == gc.get("minor_promoted_words", -1)
           + gc.get("major_evacuated_words", -1)
        and socket.get("list_cells_constructed", -1)
        >= socket.get("bytes_to_charlist_input_bytes", 0)
        and socket.get("binary_payload_proper_list_branches", -1)
        <= socket.get("bytes_to_charlist_invocations", -1)
        and gc_roots.get("running_process_root_slots")
        == gc_roots.get("x_register_root_slots", -1)
           + gc_roots.get("y_stack_root_slots", -1)
           + gc_roots.get("other_root_slots", -1)
        and gc_roots.get("running_process_root_slots", -1)
        <= gc.get("root_slots_presented", -1)
        and valid_map_updates(maps)
    )


def valid_payload(payload, expected_scheduler_count):
    if not isinstance(payload, dict) or set(payload) != {
        "schema",
        "scheduler_count",
        "scheduler_work",
        "message_path",
        "garbage_collection",
        "socket_list_construction",
        "trap_result_ownership",
        "running_process_gc_roots",
        "map_updates",
        "code_service",
        "schedulers",
    }:
        return False
    scheduler_work = payload.get("scheduler_work")
    message_path = payload.get("message_path")
    garbage_collection = payload.get("garbage_collection")
    socket_list_construction = payload.get("socket_list_construction")
    trap_result_ownership = payload.get("trap_result_ownership")
    running_process_gc_roots = payload.get("running_process_gc_roots")
    map_updates = payload.get("map_updates")
    schedulers = payload.get("schedulers")
    return (
        valid_code_service(payload.get("code_service"))
        and payload.get("schema") == "dreamvm-runtime-observation-v1"
        and payload.get("scheduler_count") == expected_scheduler_count
        and valid_observation(
            scheduler_work,
            message_path,
            garbage_collection,
            socket_list_construction,
            trap_result_ownership,
            running_process_gc_roots,
            map_updates,
        )
        and isinstance(schedulers, list)
        and len(schedulers) == expected_scheduler_count
        and all(
            isinstance(item, dict)
            and set(item) == {
                "scheduler_index",
                "scheduler_work",
                "message_path",
                "garbage_collection",
                "socket_list_construction",
                "trap_result_ownership",
                "running_process_gc_roots",
                "map_updates",
            }
            and item.get("scheduler_index") == index
            and valid_observation(
                item.get("scheduler_work"),
                item.get("message_path"),
                item.get("garbage_collection"),
                item.get("socket_list_construction"),
                item.get("trap_result_ownership"),
                item.get("running_process_gc_roots"),
                item.get("map_updates"),
            )
            for index, item in enumerate(schedulers)
        )
    )


def zero_record(keys):
    return {key: 0 for key in sorted(keys)}


def empty_map_updates():
    sites = []
    scalar_names = expected_map_site - {
        "backend", "operation", "source", "outcomes", "source_size_buckets"
    }
    for backend, operation, source in expected_map_rows:
        site = zero_record(scalar_names)
        site.update(
            {
                "backend": backend,
                "operation": operation,
                "source": source,
                "outcomes": zero_record(expected_map_outcomes),
                "source_size_buckets": zero_record(expected_map_size_buckets),
            }
        )
        sites.append(site)
    return {"sites": sites}


def empty_code_service():
    scalar_names = expected_code_operation - {"operation", "terminals"}
    operations = []
    for name in expected_code_operations:
        operation = zero_record(scalar_names)
        operation.update(
            {
                "operation": name,
                "terminals": zero_record(expected_code_terminals),
            }
        )
        operations.append(operation)
    return {
        "saturated": False,
        "terminals_conserve": True,
        "synchronous_fallbacks": zero_record(expected_code_fallbacks),
        "operations": operations,
    }


def empty_observation():
    message = zero_record(expected_message - {"mailbox_target_states"})
    message["mailbox_target_states"] = zero_record(expected_states)
    return {
        "scheduler_work": zero_record(expected_work),
        "message_path": message,
        "garbage_collection": zero_record(expected_gc),
        "socket_list_construction": zero_record(expected_socket),
        "trap_result_ownership": zero_record(expected_trap_result),
        "running_process_gc_roots": zero_record(expected_running_process_gc_roots),
        "map_updates": empty_map_updates(),
    }


def empty_payload(scheduler_count):
    payload = {
        "schema": "dreamvm-runtime-observation-v1",
        "scheduler_count": scheduler_count,
        "code_service": empty_code_service(),
        "schedulers": [],
    }
    payload.update(empty_observation())
    for index in range(scheduler_count):
        scheduler = {"scheduler_index": index}
        scheduler.update(empty_observation())
        payload["schedulers"].append(scheduler)
    return payload


def run_validator_self_test():
    base = empty_payload(expected_schedulers)
    if not valid_payload(base, expected_schedulers):
        raise SystemExit("current complete runtime-observation shape was rejected")

    invalid = []
    candidate = copy.deepcopy(base)
    candidate["map_updates"]["sites"] = []
    invalid.append(("empty map sites", candidate))
    candidate = copy.deepcopy(base)
    candidate["map_updates"]["sites"][-1] = copy.deepcopy(
        candidate["map_updates"]["sites"][0]
    )
    invalid.append(("duplicate map site", candidate))
    candidate = copy.deepcopy(base)
    candidate["map_updates"]["sites"][0]["outcomes"].pop("completed")
    invalid.append(("partial map outcomes", candidate))
    candidate = copy.deepcopy(base)
    buckets = candidate["map_updates"]["sites"][0]["source_size_buckets"]
    buckets["wrong_bucket"] = buckets.pop("0")
    invalid.append(("wrong map bucket", candidate))
    candidate = copy.deepcopy(base)
    candidate["code_service"]["synchronous_fallbacks"] = {}
    invalid.append(("empty code fallbacks", candidate))
    candidate = copy.deepcopy(base)
    candidate["code_service"]["operations"].pop()
    invalid.append(("partial code operations", candidate))
    candidate = copy.deepcopy(base)
    candidate["code_service"]["operations"][-1] = copy.deepcopy(
        candidate["code_service"]["operations"][0]
    )
    invalid.append(("duplicate code operation", candidate))
    candidate = copy.deepcopy(base)
    terminals = candidate["code_service"]["operations"][0]["terminals"]
    terminals["wrong_terminal"] = terminals.pop("reply")
    invalid.append(("wrong code terminal", candidate))
    candidate = copy.deepcopy(base)
    candidate["code_service"]["saturated"] = True
    invalid.append(("saturated code observation", candidate))
    candidate = copy.deepcopy(base)
    candidate["code_service"]["terminals_conserve"] = False
    invalid.append(("nonconserving code observation", candidate))

    for name, candidate in invalid:
        if valid_payload(candidate, expected_schedulers):
            raise SystemExit(f"invalid shape accepted: {name}")
    print("perf-liveview-load: runtime-observation validator self-test ok")


if sys.argv[1] == "--self-test":
    run_validator_self_test()
    raise SystemExit(0)

path = pathlib.Path(sys.argv[1])
payload = json.loads(path.read_text(encoding="utf-8"))
if not valid_payload(payload, expected_schedulers):
    raise SystemExit(1)
scheduler_work = payload["scheduler_work"]
message_path = payload["message_path"]
garbage_collection = payload["garbage_collection"]
socket_list_construction = payload["socket_list_construction"]
trap_result_ownership = payload["trap_result_ownership"]
running_process_gc_roots = payload["running_process_gc_roots"]
map_updates = payload["map_updates"]
code_service = payload["code_service"]
print(
    "perf-liveview-load: runtime-observation "
    f"slots={scheduler_work['useful_process_slots']} "
    f"transfers={message_path['transfer_handoffs']} "
    f"copies={message_path['payload_copy_operations']} "
    f"detaches={message_path['off_heap_detach_operations']} "
    f"alias_conversions={message_path['alias_conversions']} "
    f"receive_scans={message_path['selective_receive_scans']} "
    f"gc_moved_words="
    f"{garbage_collection['minor_promoted_words'] + garbage_collection['major_evacuated_words']} "
    f"socket_list_cells={socket_list_construction['list_cells_constructed']} "
    f"trap_local_adoptions={trap_result_ownership['certified_local_adoptions']} "
    f"trap_home_copies={trap_result_ownership['home_copy_operations']} "
    f"running_gc_roots={running_process_gc_roots['running_process_root_slots']} "
    f"running_gc_x_roots={running_process_gc_roots['x_register_root_slots']} "
    f"running_gc_y_roots={running_process_gc_roots['y_stack_root_slots']} "
    f"running_gc_other_roots={running_process_gc_roots['other_root_slots']} "
    f"map_update_sites={len(map_updates['sites'])} "
    f"code_service_saturated={code_service['saturated']}",
    file=sys.stderr,
)
PY
fi

# ===========================================================================
# LEG B: C BEAM (erl), same ebins + same sys.config.
# ===========================================================================
CBEAM_PORT="$(free_port)"
CBEAM_SYS="$TMP/cbeam-sys.config"
write_sys_config "$CBEAM_PORT" "$CBEAM_SYS"
# erl wants the config path WITHOUT the .config suffix.
CBEAM_SYS_BASE="${CBEAM_SYS%.config}"

# Build the -pa code-path args for erl.
PA_ARGS=()
for d in "${EBIN_DIRS[@]}"; do PA_ARGS+=( -pa "$d" ); done

note "booting C BEAM (erl) on HTTPS port $CBEAM_PORT ..."
# `+S N` matches the DREAM leg's scheduler count. Omitted -> erl's own default
# (the logical-core count -- 32 here), which is what the first run used.
CBEAM_S_ARGS=()
[ -n "$SCHEDULERS" ] && CBEAM_S_ARGS=( +S "$SCHEDULERS" )
# -noshell + ensure_all_started + idle. mise exec routes to pinned OTP 29.0.1.
mise exec -- erl \
  -noshell \
  "${CBEAM_S_ARGS[@]}" \
  "${PA_ARGS[@]}" \
  -config "$CBEAM_SYS_BASE" \
  -eval 'application:ensure_all_started(dream_acceptance), io:format("dream_acceptance started~n").' \
  > "$TMP/cbeam.log" 2>&1 &
CBEAM_PID=$!
if ! wait_port "$CBEAM_PORT" 60 "$CBEAM_PID"; then
  note "C BEAM endpoint did not come up; last log lines:"
  tail -20 "$TMP/cbeam.log" >&2
  fail "C BEAM leg failed to boot"
fi
sleep 2
CBEAM_DIR="$TMP/cbeam-results"; mkdir -p "$CBEAM_DIR"
note "C BEAM up; running modes [$MODES] ($CLIENTS clients, ${DURATION_MS}ms)..."
run_all_modes "$CBEAM_PORT" "$CBEAM_DIR"
stop_daemon_bounded "$CBEAM_PID" 30 "$TMP/cbeam.log"
CBEAM_PID=""

# ===========================================================================
# Ratios + verdict, per mode.
#
# Each mode has one "rate" metric (higher=better, ratio = C-BEAM/DREAM) and two
# "latency" metrics (lower=better, ratio = DREAM/C-BEAM). The metric KEYS in the
# JSON differ per mode; the python helper below knows each mode's keys and
# verdicts each ratio against the 1.5x bar.
# ===========================================================================
echo
echo "=== Phoenix LiveView under load -- DREAM vs C BEAM (Workload class 1) ==="
echo "  app    : dream_acceptance (real TLS WS; ping/pong + LiveView fan-out)"
echo "  DREAM  : $DREAMVM_BIN (assembled Phoenix host)"
echo "  C BEAM : mise OTP $OTP_REL (29.0.1 pinned)"
echo "  host   : $(uname -sm), $(nproc) CPUs"
echo "  +S     : ${SCHEDULERS:-<each VM default: erl=ncpu, dream daemon=1 -- MISMATCHED>}"
echo "  load   : $CLIENTS clients/subscribers, ${DURATION_MS}ms; pipeline $PIPELINE, bumps $BUMPS, churns $CHURNS"
[ -n "$ROUNDTRIPS_PER_CLIENT" ] \
  && echo "  fixed  : $ROUNDTRIPS_PER_CLIENT saturation roundtrips per client"
echo "  Convention: rate ratio = C-BEAM/DREAM, latency ratio = DREAM/C-BEAM."
echo "  Lower is better; <=1.5 PASSES the v0.6 bar; >1.5 means DREAM slower."
echo

OVERALL=0
for m in $MODES; do
  D_JSON="$(cat "$DREAM_DIR/$m.json")"
  C_JSON="$(cat "$CBEAM_DIR/$m.json")"
  MODE_OUT="$(python3 - "$m" "$D_JSON" "$C_JSON" <<'PY'
import sys, json
mode, d_raw, c_raw = sys.argv[1], sys.argv[2], sys.argv[3]
d, c = json.loads(d_raw), json.loads(c_raw)
bar = 1.5

# (label, dream_key, cbeam_key, direction) where direction is "rate"
# (higher better, ratio C/D) or "lat" (lower better, ratio D/C).
SPEC = {
  "pingpong": [
    ("throughput (rt/s)", "throughput_per_sec", "rate"),
    ("latency p50 (us)",  "p50_us",             "lat"),
    ("latency p99 (us)",  "p99_us",             "lat"),
  ],
  "saturation": [
    ("sat throughput rt/s","throughput_per_sec","rate"),
    ("latency p50 (us)",   "p50_us",            "lat"),
    ("latency p99 (us)",   "p99_us",            "lat"),
  ],
  "fanout": [
    ("deliveries/sec",     "deliveries_per_sec","rate"),
    ("fanout p50 (us)",    "fanout_p50_us",     "lat"),
    ("fanout p99 (us)",    "fanout_p99_us",     "lat"),
  ],
  "presence": [
    ("presence_diff/sec",  "diffs_per_sec",     "rate"),
    ("churn p50 (us)",     "p50_us",            "lat"),
    ("churn p99 (us)",     "p99_us",            "lat"),
  ],
}
rows = SPEC[mode]
lines = []
mode_pass = True
for label, key, direction in rows:
    dv = float(d.get(key, 0.0))
    cv = float(c.get(key, 0.0))
    if direction == "rate":
        ratio = (cv/dv) if dv > 0 else float('inf')
    else:
        ratio = (dv/cv) if cv > 0 else float('inf')
    verdict = "PASS" if ratio <= bar else "FAIL"
    if verdict == "FAIL":
        mode_pass = False
    lines.append(f"  {label:<22}{dv:>14.1f}{cv:>14.1f}{ratio:>9.2f}x{verdict:>9}")
d_err = d.get("errors", "?"); c_err = c.get("errors", "?")
print(f"--- mode: {mode} ---")
print(f"  {'metric':<22}{'DREAM':>14}{'C BEAM':>14}{'ratio':>10}{'verdict':>9}")
print("\n".join(lines))
print(f"  errors: DREAM={d_err} C BEAM={c_err}")
print(f"  mode verdict: {'PASS' if mode_pass else 'FAIL'}")
sys.exit(0 if mode_pass else 1)
PY
)"
  MODE_RC=$?
  echo "$MODE_OUT"
  echo
  [ "$MODE_RC" -ne 0 ] && OVERALL=1
done

echo "  Scope: server-side channel + LiveView paths over real TLS WS, single-node."
echo "    pingpong/saturation = Phoenix.Channel handle_in -> reply -> WS frame."
echo "    fanout = 1 publish -> N LiveView re-render diffs (PubSub amplification)."
echo "    presence = Presence.track/untrack -> presence_diff propagation."
echo "  NOT browser render; cross-node fan-out/presence proven correct by"
echo "  tests/cluster.rs (here measured single-node for throughput)."
echo
[ "$OVERALL" -eq 0 ] && echo "  OVERALL: PASS" || echo "  OVERALL: FAIL (a mode breached 1.5x)"
exit "$OVERALL"
