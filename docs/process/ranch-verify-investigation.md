# Ranch 2.2.0 verification probe

<!-- STATUS: PARTIAL -->
<!-- B1 (prim_tty on_load / kernel supervisor): CLOSED -- prim_file/prim_buffer
     on_load short-circuits landed; kernel supervisor boots.
     B2 (file_server_2 not running): CLOSED -- Chain-A fully landed.
     B3 (erpc:call not wired): CLOSED -- commit "feat(host-runtime): erpc host
     + HostOp::SpawnReply requester widening (ADR 0015 C9)".
     However, a live ranch echo round-trip probe under DREAM has not been
     executed since these fixes landed. The "FAIL" verdict at the bottom
     predates Chain-A; the underlying blockers are gone. -->
<!-- Groomed: 2026-06-13 -->

**STATUS: PARTIAL (all named blockers closed; live probe not re-run)**

B1 (prim_tty cascade), B2 (file_server_2), and B3 (erpc:call) are all
confirmed closed in code. The ranch echo round-trip probe has not been
re-run since Chain-A and the erpc host landed. The BIF surface analysis
("What passes today") remains accurate. A fresh live probe would confirm
the end-to-end path; that is the logical next step. The cowboy follow-on
plan (especially `erlang:decode_packet/3`) remains valid forward-looking
context.

---

Static investigation of ranch 2.2.0 against DREAM's current BIF surface.
Goal: surface the first failure mode, rank the concrete blockers, and
plan the Cowboy follow-on. No live DREAM run attempted -- static analysis
of DREAM's source plus a verified C BEAM smoke run.

Date: 2026-06-06.

---

## Source provenance

Ranch source is not checked out under `~/github/ninenines/`. It is
available as the hex package tarball at:

    ~/projects/docs-md/artifacts/erlang/ranch/2.2.0/source-ranch-2.2.0.tar

Extraction and compilation:

    mkdir -p /tmp/ranch-src
    cd /tmp/ranch-src
    tar -xzf <(tar -xOf .../source-ranch-2.2.0.tar contents.tar.gz)
    erlc -o ebin src/*.erl

Compiled cleanly against OTP 29.0.1 with two expected warnings (behaviour
`ranch_transport` not found at compile time -- it is defined within ranch
itself and the compilation order is alphabetical; harmless).

---

## Probe code

### Echo protocol (ranch_echo_protocol.erl)

```erlang
-module(ranch_echo_protocol).
-behaviour(ranch_protocol).
-export([start_link/3]).
-export([init/3]).

start_link(Ref, Transport, Opts) ->
    {ok, proc_lib:spawn_link(?MODULE, init, [Ref, Transport, Opts])}.

init(Ref, Transport, _Opts) ->
    {ok, Socket} = ranch:handshake(Ref),
    loop(Socket, Transport).

loop(Socket, Transport) ->
    case Transport:recv(Socket, 0, 30000) of
        {ok, Data} ->
            Transport:send(Socket, Data),
            loop(Socket, Transport);
        {error, _} ->
            Transport:close(Socket)
    end.
```

### Driver script (verified under C BEAM)

```erlang
%% Requires ssl to be started first -- ranch.app lists ssl in applications.
ok = application:start(crypto),
ok = application:start(asn1),
ok = application:start(public_key),
ok = application:start(ssl),
ok = application:start(ranch),
{ok, _} = ranch:start_listener(echo_listener, ranch_tcp,
    #{socket_opts => [{port, 0}]}, ranch_echo_protocol, #{}),
Port = ranch:get_port(echo_listener),
{ok, Sock} = gen_tcp:connect({127,0,0,1}, Port, [binary, {active, false}]),
ok = gen_tcp:send(Sock, <<"ping">>),
{ok, <<"ping">>} = gen_tcp:recv(Sock, 0, 5000),
io:format("PASS: ranch echo round-trip ok~n"),
gen_tcp:close(Sock).
```

**C BEAM result: PASS** -- `ranch listener on port <N>` / `PASS: ranch echo
round-trip ok` printed cleanly and the process exited 0.

---

## First failure mode under DREAM

### What happens immediately

`ranch.app` lists `{applications, [kernel, stdlib, ssl]}`. The OTP
`application_controller` enforces this dependency graph: it will not start
ranch until ssl is already running. So the first thing that breaks is:

```
application:start(ranch)
  -> {error, {not_started, ssl}}
```

This is not a ranch bug or a DREAM BIF gap -- it is correct OTP dependency
enforcement. Ranch needs the ssl OTP application running before it starts.

### Why ssl is not running in DREAM today

DREAM's current boot path (see `crates/dreamvm/tests/phase3_otp_boot.rs`
and `docs/process/plan.md` "Now" section) stops at the kernel supervisor.
In OTP 29.0.1, `prim_tty` calls `erlang:load_nif/2` at startup; DREAM
returns `{error, notsup}` from its NIF loader, which causes
`standard_error_sup` to terminate and the kernel boot to fail. The test is
marked `#[ignore]` pending resolution of the `prim_tty` NIF path.

Starting ssl on top of a broken kernel is not viable. The fix chain is:

    prim_tty load_nif graceful handling
    -> kernel supervisor boots
    -> file_server_2 boots (plan.md "Up next" #2)
    -> crypto / asn1 / public_key / ssl application start chain

---

## Concrete blockers (ranked)

### B1: `prim_tty`'s `erlang:load_nif/2` call kills the kernel supervisor

**Where:** OTP 29.0.1 `lib/kernel/src/standard_error.erl` -> `prim_tty`
on_load -> `erlang:load_nif/2`.

**DREAM behaviour:** `load_nif` returns `{error, notsup}`. The `prim_tty`
on_load fails, the `standard_error_sup` child fails to start, the kernel
supervisor terminates, `application:ensure_all_started(kernel)` fails.

**Impact:** blocks everything above it. No kernel = no supervisor tree =
no application controller fully running = no `application:start(ranch)`.

**Fix direction:** handle `prim_tty`'s `load_nif` gracefully -- either
stub the NIF return so on_load succeeds, or add a native `prim_tty` shim
(`/dev/null` sink that satisfies `standard_error`'s write path without
true NIF loading). Already documented in `crates/dreamvm/tests/
phase3_otp_boot.rs` lines 114-120 and `docs/process/plan.md` "Now".

### B2: `file_server_2` not running (Chain A AC boot)

**Where:** `kernel/src/file_server.erl` `start_link/0` -- the kernel
supervisor's `file_server_2` child. Required before any file I/O via
`file:open/2`, `file:read/1`, etc.

**DREAM behaviour:** `file_server_2` is not yet started via the real OTP
AC kernel supervisor path. The next hard gate after the prim_tty issue
(plan.md "Up next" #2). Without it, any OTP application that opens files
at startup (ssl reads cert stores, crypto loads provider config, etc.)
will fail.

**Impact:** blocks the ssl startup chain and therefore ranch. Even after
B1 is fixed, the ssl application start path calls into the file stack.

**Fix direction:** land `file_server_2` boot via the kernel supervisor
(plan.md "Up next" #2). This is the planned next item after `user_drv`.

### B3: `erpc:call` not wired (used by `ranch:stop_listener`)

**Where:** `ranch.erl` line 208: `erpc:call(node(), fun() ->
stop_listener1(Ref) end, 300000)`.

**DREAM behaviour:** `erpc` is pure Erlang (loads from OTP), but the
`SPAWN_REQUEST` DOP it uses for local anonymous-fun calls is not wired
in DREAM's distribution layer (backlog entry `erly-erpc-host-tokio`).
`ranch:stop_listener/1` hangs or crashes under DREAM.

**Impact:** not a boot blocker. `start_listener` and the echo round-trip
do not call `stop_listener`. The probe works without it. However, any
clean teardown path (test cleanup, rolling reloads) is broken until this
lands.

**Fix direction:** wire `erpc`'s `SPAWN_REQUEST` handler
(`erly-erpc-host-tokio` in backlog). The probe can skip `stop_listener`
until then.

---

## What passes today (ranch-facing BIF surface)

The following ranch-required BIFs are already implemented in DREAM and
would work once the kernel boots:

- `counters:new/2`, `counters:get/2`, `counters:add/3`, `counters:info/1`
  (used by `ranch_conns_sup` for accept/terminate stats)
- `gen_tcp:listen/2`, `gen_tcp:accept/2`, `gen_tcp:send/2`,
  `gen_tcp:recv/3`, `gen_tcp:close/1`, `gen_tcp:controlling_process/2`
- `inet:setopts/2`, `inet:getopts/2`, `inet:peername/1`, `inet:sockname/1`,
  `inet:port/1`
- `ets:new/2`, `ets:insert/2`, `ets:lookup/2`, `ets:match/2`,
  `ets:match_delete/2`, `ets:delete/2`, `ets:lookup_element/3`,
  `ets:insert_new/2`
- `gen_server:start_link/3,4`, `gen_server:call/2,3`
- `supervisor:start_link/2`, `supervisor:start_child/2`,
  `supervisor:which_children/1`, `supervisor:terminate_child/2`,
  `supervisor:delete_child/2`, `supervisor:count_children/1`
- `proc_lib:start_link/3`, `proc_lib:init_ack/2`, `proc_lib:spawn_link/3`
- `code:ensure_loaded/1`, `erlang:function_exported/3`

Modules load cleanly (pinned by `phase3_otp_module_loadability.rs`):
`proc_lib`, `supervisor`, `gen_server`, `gen`, `lists`, `maps`.

---

## Ranch end-to-end result

**FAIL** (not reached). The dependency chain is blocked at B1 (`prim_tty`
/ kernel supervisor) before ranch can start. The BIF surface required for
the ranch echo round-trip is largely in place; the blocker is the boot
substrate, not the ranch-specific BIF gaps.

The C BEAM smoke confirms the probe code is correct. Once B1 and B2 land,
the ranch echo round-trip probe can run against DREAM with no further BIF
additions required (erpc/B3 only affects teardown, not the happy path).

---

## Cowboy follow-on plan

Cowboy 2.x uses ranch as its TCP acceptor pool. The cowboy-specific
additions on top of this ranch investigation are:

1. **HTTP/1.1 routing kernel** (`cowboy_http`): gen_statem, binary
   pattern matching, `erlang:decode_packet/3`. DREAM's gen_statem is
   unimplemented (pure Erlang module, should auto-load; but
   `erlang:decode_packet/3` is a BIF gap -- check compat matrix).

2. **WebSocket upgrade** (`cowboy_websocket`): crypto-based masking
   (`crypto:exor/2`), binary frame assembly. `crypto:exor/2` is not in
   DREAM's current crypto BIF surface (DREAM has hash + HMAC + CSPRNG).

3. **`cowboy_clock` timer loop**: uses `timer:send_interval/2` --
   implemented in DREAM.

4. **cowboy_app depends on ranch**: so B1+B2 fix unblocks both ranch and
   cowboy boot simultaneously.

Pre-requisite ordering: `B1 (prim_tty) -> B2 (file_server_2) -> ranch
echo round-trip passes -> cowboy boot -> cowboy HTTP/1.1 round-trip ->
cowboy WS upgrade`.

`erlang:decode_packet/3` should be the first cowboy-specific BIF to
implement; it is the HTTP/1.1 line parser. Check the compat matrix for
current status before starting that work.
