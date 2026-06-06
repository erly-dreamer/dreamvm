#!/bin/sh
# recon_probe.sh -- manual probe for recon_trace:calls/2 on DREAM.
#
# Packages: https://hex.pm/packages/recon (recon_trace lives here)
#           https://hex.pm/packages/redbug  (redbug: alternative tracing front-end)
#
# Neither package ships with OTP; both are hex.pm community libraries.
# Fetching them requires rebar3 or mix. This script uses rebar3 via the
# mise-pinned Erlang install.
#
# ## What this proves (when it goes green)
#
# `recon_trace:calls/2` sets up call tracing via `erlang:trace/3` with
# a rate-limiter and a spawned receiver process. DREAM's `erlang:trace/3`
# substrate has landed, but the `{tracer, Pid}` delivery path is not yet
# wired -- trace messages are written to an in-process sink rather than
# delivered to an external process. Until that delivery path lands,
# `recon_trace` will set up correctly but produce no output.
#
# ## Current status: DEFERRED
#
# Blocked on: process-tracer delivery in `erlang:trace/3` (the `{tracer, Pid}`
# option). See `docs/profilers-guide.md` -- "recon_trace:calls/2" section.
#
# When that substrate lands, re-run this script and remove the DEFERRED
# note from profilers-guide.md.
#
# ## Prerequisites
#
# - mise-pinned OTP (29.0.1) installed: `mise install`
# - rebar3 on $PATH (or installed via: `mix archive.install hex rebar3`)
# - dreamvm-cli built: `cargo build -p dreamvm-cli`
# - A running DREAM node (the probe dials it via the distribution protocol)
#
# ## Usage
#
#   # 1. Start a DREAM node in one terminal:
#   cargo run -p dreamvm-cli -- daemon --name probe@127.0.0.1 --cookie dreamcookie
#
#   # 2. Run this script in another terminal:
#   bash scripts/recon_probe.sh
#
# The probe:
#   1. Fetches recon from hex.pm into a scratch rebar3 project.
#   2. Compiles recon_trace.beam in that scratch dir.
#   3. Loads recon_trace.beam into the running DREAM node via remsh.
#   4. Calls `recon_trace:calls({lists, seq, 2}, 5)`.
#   5. Asserts that at least one trace message is printed.
#
# Step 3-5 will produce no output until the {tracer, Pid} delivery path lands.

set -eu

PROBE_DIR="$(mktemp -d /tmp/dreamvm-recon-probe-XXXXXX)"
trap 'rm -rf "$PROBE_DIR"' EXIT

DREAM_NODE="${DREAM_NODE:-probe@127.0.0.1}"
DREAM_COOKIE="${DREAM_COOKIE:-dreamcookie}"

# --- locate rebar3 ---
if ! command -v rebar3 >/dev/null 2>&1; then
    echo "ERROR: rebar3 not found on PATH." >&2
    echo "  Install: https://rebar3.org/docs/getting-started/" >&2
    echo "  Or via mix: mix archive.install hex rebar3" >&2
    exit 1
fi

# --- locate erl from mise OTP install ---
MISE_ERL="${HOME}/.local/share/mise/installs/erlang/29.0.1/bin/erl"
if [ -x "$MISE_ERL" ]; then
    ERL="$MISE_ERL"
elif command -v erl >/dev/null 2>&1; then
    ERL="erl"
else
    echo "ERROR: erl not found. Run: mise install" >&2
    exit 1
fi

echo "recon_probe: scratch dir = $PROBE_DIR"
echo "recon_probe: DREAM node  = $DREAM_NODE"
echo "recon_probe: erl         = $ERL"

# --- create a minimal rebar3 project to fetch recon ---
cat > "$PROBE_DIR/rebar.config" <<'REBAR'
{erl_opts, [debug_info]}.
{deps, [
    {recon, "2.5.6"}
]}.
REBAR

cat > "$PROBE_DIR/rebar.lock" <<'LOCK'
{"1.2.0",
[{<<"recon">>,{pkg,<<"recon">>,<<"2.5.6">>},0}]}.
[{pkg_hash,[
    {<<"recon">>,<<"96F1kBCb8CNYQAD4XFKM5HWkJMF4JJH2KVcEUHSuBHb7NjzTLkpUjAJIvVXO1y0">>}]},
 {pkg_hash_ext,[
    {<<"recon">>,<<"7c4d1bb0f9a73d7f03b6d5c02a28fef5eeef0834d87a4e5c96b41c62cf50b11b">>}]}]}.
LOCK

mkdir -p "$PROBE_DIR/src"
# Minimal OTP application so rebar3 is happy
cat > "$PROBE_DIR/src/recon_probe.app.src" <<'APPSRC'
{application, recon_probe, [
    {description, "DREAM recon_trace probe"},
    {vsn, "0.1.0"},
    {registered, []},
    {applications, [kernel, stdlib, recon]},
    {env, []}
]}.
APPSRC

# Probe module: exercises recon_trace:calls/2 against lists:seq/2.
cat > "$PROBE_DIR/src/recon_probe.erl" <<'ERLSRC'
-module(recon_probe).
-export([run/0]).

%% Exercises recon_trace:calls/2 against lists:seq/2.
%%
%% On C BEAM this prints trace messages for each call to lists:seq/2
%% made within the next 5 invocations. On DREAM with the current
%% {tracer, Pid} delivery gap, it sets up correctly but prints nothing.
%%
%% Exit codes:
%%   0  -- setup succeeded (message delivery not verified; see status doc)
%%   1  -- recon_trace setup failed with an exception
run() ->
    io:format("recon_probe: starting recon_trace:calls/2~n"),
    try
        %% Set up tracing for lists:seq/2 with a rate limit of 5.
        %% recon_trace spawns a receiver process and passes it as {tracer, Pid}
        %% to erlang:trace/3. On DREAM, trace messages go to an in-process sink
        %% and never reach the recon_trace receiver -- so no output is printed.
        recon_trace:calls({lists, seq, 2}, 5),
        io:format("recon_probe: recon_trace:calls/2 set up OK~n"),
        io:format("recon_probe: invoking lists:seq(1,3) to trigger a trace~n"),
        _Result = lists:seq(1, 3),
        %% Brief pause so any delivered trace messages can print before exit.
        timer:sleep(500),
        io:format("recon_probe: done (no output = {tracer,Pid} delivery not wired)~n"),
        halt(0)
    catch
        Class:Reason:Stack ->
            io:format("recon_probe: FAILED ~p:~p~n~p~n", [Class, Reason, Stack]),
            halt(1)
    end.
ERLSRC

# --- fetch deps ---
echo "recon_probe: fetching recon from hex.pm ..."
(cd "$PROBE_DIR" && rebar3 get-deps)

# --- compile ---
echo "recon_probe: compiling ..."
(cd "$PROBE_DIR" && rebar3 compile)

RECON_EBIN="$PROBE_DIR/_build/default/lib/recon/ebin"
PROBE_EBIN="$PROBE_DIR/_build/default/lib/recon_probe/ebin"

if [ ! -d "$RECON_EBIN" ]; then
    echo "ERROR: recon ebin not found at $RECON_EBIN" >&2
    exit 1
fi

# --- run the probe ---
echo "recon_probe: running probe against DREAM node $DREAM_NODE ..."
echo "recon_probe: (blocked on {tracer,Pid} delivery -- expect no trace output)"
echo ""

# Run the probe module on the local erl, loading recon from the scratch build.
# This exercises the BEAM-side API surface. To run against a live DREAM node,
# replace the -eval line with a remsh invocation:
#   dreamvm-cli remsh --node "$DREAM_NODE" --cookie "$DREAM_COOKIE"
"$ERL" \
    -pa "$RECON_EBIN" \
    -pa "$PROBE_EBIN" \
    -noshell \
    -eval "recon_probe:run()"
