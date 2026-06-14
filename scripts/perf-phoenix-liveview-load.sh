#!/usr/bin/env bash
#
# perf-phoenix-liveview-load.sh -- Workload class 1 (Phoenix LiveView under
# load) perf rig: DREAM vs C BEAM on the real application message path.
#
# WHAT THIS IS
#   The load rig named-but-missing in
#   `docs/process/perf-bar-current-2026-06-14.md` ("What was NOT measured":
#   Class-1 Phoenix-LiveView under load). ADR 0018 establishes that the REAL
#   v0.6 perf gate is the application workloads (Phoenix LiveView, dist
#   throughput, cold start), NOT the compute microbenches (fib is the
#   structural switch-interpreter dispatch floor). This rig measures that gate
#   on the slice that runs on a headless box: the server-side Phoenix.Channel
#   ping/pong round-trip under N concurrent TLS WebSocket clients.
#
#   It boots the SAME compiled `dream_acceptance` Phoenix app (the acceptance
#   suite's app, already proven byte-correct on both VMs) on:
#     (a) DREAM   -- the shipped flip-ON release `dreamvm-cli daemon`.
#     (b) C BEAM  -- the mise-pinned OTP 29.0.1 `erl`, same ebins on the code
#                    path, same HTTPS sys.config, `application:ensure_all_started`.
#   then drives identical load against each via the `ws-load-client` binary and
#   computes the DREAM/C-BEAM ratio per metric, verdicting against 1.5x.
#
# WHAT IT MEASURES (and what it does NOT -- honest scope)
#   MEASURES: throughput (channel round-trips/sec) and per-round-trip latency
#   (p50/p99) of the Phoenix.Channel handle_in/3 dispatch -> reply -> serialize
#   -> WS frame path, end to end over real TLS WebSockets, under concurrency.
#   This is the message/IO-bound application hot path -- exactly ADR 0018's
#   Class-1 gate, where a BeamAsm-class JIT contributes ~1x and the substrate
#   (scheduler + mailbox + IO) is the lever.
#   DOES NOT MEASURE: browser render time, LiveView diff computation, PubSub
#   fan-out, or Presence churn. The channel ping/pong is the FLOOR of the
#   LiveView-event server path (mount/event/diff is strictly heavier), so this
#   is a clearly-labelled lower-bound proxy for LiveView-event throughput.
#
# CONVENTION (matches the other rigs + the readiness-audit Gate-2 table)
#   ratio = C-BEAM-metric / DREAM-metric for throughput (>=1 means DREAM slower;
#   <=1.5 PASSES), and DREAM-latency / C-BEAM-latency for latency (>=1 means
#   DREAM slower; <=1.5 PASSES). Lower is better in both; >1.5 = FAIL.
#
# USAGE
#   scripts/perf-phoenix-liveview-load.sh
#   CLIENTS=32 DURATION_MS=8000 scripts/perf-phoenix-liveview-load.sh
#   DREAM_BIN=/path/to/dreamvm-cli scripts/perf-phoenix-liveview-load.sh
#
# ENV OVERRIDES
#   CLIENTS      concurrent WS clients (default 32).
#   DURATION_MS  load duration per VM, ms (default 5000).
#   DREAM_BIN    release dreamvm-cli path (default: auto-built).
#   KEEP_TMP     if set, leave the temp dir for inspection.
#
# EXIT STATUS
#   0  both legs ran and ALL measured ratios are within the 1.5x bar.
#   1  build failed, a leg could not boot, or a ratio breached 1.5x.
#
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

CLIENTS="${CLIENTS:-32}"
DURATION_MS="${DURATION_MS:-5000}"

fail() { echo "perf-liveview-load: $*" >&2; exit 1; }
note() { echo "perf-liveview-load: $*" >&2; }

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
# Build: release dreamvm-cli + the ws-load-client driver.
# ---------------------------------------------------------------------------
TARGET_DIR="$(cd "$ROOT" && cargo metadata --no-deps --format-version 1 2>/dev/null \
  | python3 -c "import json,sys; print(json.load(sys.stdin)['target_directory'])")"

if [ -n "${DREAM_BIN:-}" ]; then
  [ -x "$DREAM_BIN" ] || fail "DREAM_BIN not executable: $DREAM_BIN"
else
  note "building release dreamvm-cli..."
  ( cd "$ROOT" && cargo build --release -p dreamvm-cli ) >&2 || fail "release build of dreamvm-cli failed"
  DREAM_BIN="$TARGET_DIR/release/dreamvm-cli"
  [ -x "$DREAM_BIN" ] || fail "built binary not found at $DREAM_BIN"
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

OTP_LIB="$HOME/.local/share/mise/installs/erlang/29.0.1/lib"
ELIXIR_LIB="$HOME/.local/share/mise/installs/elixir/1.20.0-rc.6-otp-29/lib"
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

# Run the load client and echo its JSON result line.
run_client() {
  local port="$1"
  "$LOAD_BIN" --port "$port" --ca "$CA" --cert "$CERT" --key "$KEY" \
    --clients "$CLIENTS" --duration-ms "$DURATION_MS" 2> >(sed 's/^/    /' >&2)
}

json_field() { python3 -c "import json,sys; print(json.load(sys.stdin)['$1'])"; }

# ===========================================================================
# LEG A: DREAM daemon.
# ===========================================================================
DREAM_PORT="$(free_port)"
DREAM_SYS="$TMP/dream-sys.config"
write_sys_config "$DREAM_PORT" "$DREAM_SYS"

# dist-less dream.toml: just the code paths + start_apps (mirrors the harness's
# no-dist single-daemon shape -- the simplest representative serving shape).
DREAM_TOML="$TMP/dream.toml"
{
  echo "[code]"
  printf 'paths = ['
  first=1
  for d in "${EBIN_DIRS[@]}"; do
    if [ "$first" -eq 1 ]; then first=0; else printf ', '; fi
    printf '"%s"' "$d"
  done
  printf ']\n\n'
  echo "[boot]"
  echo 'start_apps = ["dream_acceptance"]'
} > "$DREAM_TOML"

note "booting DREAM daemon on HTTPS port $DREAM_PORT ..."
"$DREAM_BIN" daemon --config "$DREAM_TOML" --sys-config "$DREAM_SYS" \
  > "$TMP/dream.log" 2>&1 &
DREAM_PID=$!
if ! wait_port "$DREAM_PORT" 60 "$DREAM_PID"; then
  note "DREAM endpoint did not come up; last log lines:"
  tail -20 "$TMP/dream.log" >&2
  fail "DREAM leg failed to boot"
fi
# Warm-up: let the first-request module autoloads settle before timing.
sleep 2
note "DREAM up; running load ($CLIENTS clients, ${DURATION_MS}ms)..."
DREAM_JSON="$(run_client "$DREAM_PORT")"
[ -n "$DREAM_JSON" ] || fail "DREAM load client produced no JSON"
echo "  DREAM:  $DREAM_JSON" >&2
kill -TERM "$DREAM_PID" 2>/dev/null; wait "$DREAM_PID" 2>/dev/null; DREAM_PID=""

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
# -noshell + ensure_all_started + idle. mise exec routes to pinned OTP 29.0.1.
mise exec -- erl \
  -noshell \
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
note "C BEAM up; running load ($CLIENTS clients, ${DURATION_MS}ms)..."
CBEAM_JSON="$(run_client "$CBEAM_PORT")"
[ -n "$CBEAM_JSON" ] || fail "C BEAM load client produced no JSON"
echo "  C BEAM: $CBEAM_JSON" >&2
kill -TERM "$CBEAM_PID" 2>/dev/null; wait "$CBEAM_PID" 2>/dev/null; CBEAM_PID=""

# ===========================================================================
# Ratios + verdict.
# ===========================================================================
D_TP="$(echo "$DREAM_JSON" | json_field throughput_per_sec)"
C_TP="$(echo "$CBEAM_JSON" | json_field throughput_per_sec)"
D_P50="$(echo "$DREAM_JSON" | json_field p50_us)"
C_P50="$(echo "$CBEAM_JSON" | json_field p50_us)"
D_P99="$(echo "$DREAM_JSON" | json_field p99_us)"
C_P99="$(echo "$CBEAM_JSON" | json_field p99_us)"
D_ERR="$(echo "$DREAM_JSON" | json_field errors)"
C_ERR="$(echo "$CBEAM_JSON" | json_field errors)"

# throughput ratio = C/D (>=1 = DREAM slower); latency ratio = D/C.
read -r TP_RATIO P50_RATIO P99_RATIO VERDICT <<EOF
$(python3 - "$C_TP" "$D_TP" "$D_P50" "$C_P50" "$D_P99" "$C_P99" <<'PY'
import sys
c_tp,d_tp,d_p50,c_p50,d_p99,c_p99 = map(float, sys.argv[1:7])
tp = (c_tp/d_tp) if d_tp>0 else float('inf')
p50 = (d_p50/c_p50) if c_p50>0 else float('inf')
p99 = (d_p99/c_p99) if c_p99>0 else float('inf')
bar = 1.5
verdict = "PASS" if (tp<=bar and p50<=bar and p99<=bar) else "FAIL"
print(f"{tp:.2f} {p50:.2f} {p99:.2f} {verdict}")
PY
)
EOF

echo
echo "=== Phoenix LiveView under load -- DREAM vs C BEAM (Workload class 1) ==="
echo "  app        : dream_acceptance (Phoenix.Channel ping/pong, real TLS WS)"
echo "  DREAM      : $DREAM_BIN (shipped flip-ON)"
echo "  C BEAM     : mise OTP $OTP_REL (29.0.1 pinned)"
echo "  host       : $(uname -sm), $(nproc) CPUs"
echo "  load       : $CLIENTS concurrent clients, ${DURATION_MS}ms each"
echo
printf "  %-22s %14s %14s %10s %8s\n" "metric" "DREAM" "C BEAM" "ratio" "verdict"
printf "  %-22s %14.1f %14.1f %10s %8s\n" "throughput (rt/s)" "$D_TP" "$C_TP" "${TP_RATIO}x" \
  "$(awk -v r="$TP_RATIO" 'BEGIN{print (r<=1.5)?"PASS":"FAIL"}')"
printf "  %-22s %14.1f %14.1f %10s %8s\n" "latency p50 (us)" "$D_P50" "$C_P50" "${P50_RATIO}x" \
  "$(awk -v r="$P50_RATIO" 'BEGIN{print (r<=1.5)?"PASS":"FAIL"}')"
printf "  %-22s %14.1f %14.1f %10s %8s\n" "latency p99 (us)" "$D_P99" "$C_P99" "${P99_RATIO}x" \
  "$(awk -v r="$P99_RATIO" 'BEGIN{print (r<=1.5)?"PASS":"FAIL"}')"
echo "  errors: DREAM=$D_ERR C BEAM=$C_ERR"
echo
echo "  Convention: throughput ratio = C-BEAM/DREAM, latency ratio = DREAM/C-BEAM."
echo "  Lower is better; <=1.5 PASSES the v0.6 bar. >1.5 means DREAM slower."
echo "  Scope: server-side channel round-trip (handle_in/3 -> reply -> WS frame)."
echo "  A lower-bound proxy for LiveView-event throughput; NOT browser render,"
echo "  NOT PubSub fan-out, NOT Presence churn (see the perf doc gap section)."
echo
echo "  Overall verdict: $VERDICT"

[ "$VERDICT" = "PASS" ] && exit 0 || exit 1
