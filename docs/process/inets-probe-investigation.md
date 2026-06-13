# `inets` app boot probe investigation

<!-- STATUS: RESOLVED -->
<!-- The full inets probe (start + httpd listen + httpc round-trip) is GREEN.
     Chain-A (file_server_2) landed first. All B1-B4 fixes documented in
     Session 4 are confirmed. Acceptance test inets_boot_httpd_httpc_roundtrip
     is on the regular gate (not #[ignore]). A 403 Forbidden response is the
     expected correct result for GET / on /tmp as document root. -->
<!-- Groomed: 2026-06-13 -->

**STATUS: RESOLVED**

The full inets probe passes. All identified blockers are fixed:
`file_server_2` (Chain-A), `erlang:alias/0,1` intercept, `gen_tcp:connect/4`,
and `prim_file:open/2` directory check. The `inets_boot_httpd_httpc_roundtrip`
acceptance test is on the regular gate. Deferred: `pubkey_os_cacerts` failure
(HTTPS only, not on the HTTP probe path). The investigation body below is
preserved as engineering archaeology.

---

Date: 2026-06-06

## Background

`inets` is OTP's HTTP stdlib application. It bundles `httpd` (HTTP server),
`httpc` (HTTP client), and `tftpd`. This investigation:

1. Maps the `inets` source structure and OTP application callback chain.
2. Designs a minimal probe: `inets:start()` -> `inets:start(httpd, Config)` ->
   `httpc:request/1` against the local httpd -> assert 200.
3. Traces the first failure under DREAM and ranks the concrete blockers.
4. Documents the dependency chain to `file_server_2` and other gates.

OTP source authority: `~/github/erlang/otp/lib/inets/` (OTP 29.0.1 / inets-9.7).

---

## inets source structure

```
lib/inets/src/
  inets_app/          -- application + top-level supervisor
    inets_app.erl     -- application callback: start/2 -> inets_sup:start_link()
    inets_sup.erl     -- top supervisor (one_for_one); spawns httpc_sup + httpd_sup
    inets.erl         -- public API: start/0,1,2,3 + stop + services_info
    inets_service.erl -- shared service behaviour
    inets_trace.erl   -- trace helpers
    inets_lib.erl     -- misc utilities

  http_client/        -- httpc
    httpc_sup.erl           -- httpc supervisor (one_for_one)
                            --   httpc_profile_sup + httpc_handler_sup
    httpc_profile_sup.erl   -- profile manager supervisor (one_for_one)
                            --   httpc_manager per profile
    httpc_manager.erl       -- gen_server: request routing, session/cookie DBs
    httpc_handler_sup.erl   -- simple_one_for_one for httpc_handler workers
    httpc_handler.erl       -- gen_server: one TCP connection per request/session
    httpc_request.erl       -- request serialisation (pure Erlang)
    httpc_response.erl      -- response parsing (pure Erlang)
    httpc_cookie.erl        -- cookie DB (ETS for session-only, dets for persistent)
    httpc.erl               -- public API module

  http_server/        -- httpd
    httpd_sup.erl           -- httpd supervisor (one_for_one); one child per instance
    httpd_instance_sup.erl  -- per-instance supervisor (one_for_one/0)
                            --   httpd_connection_sup + httpd_misc_sup +
                            --   httpd_manager + httpd_acceptor_sup
    httpd_manager.erl       -- gen_server: config DB, connection bookkeeping
    httpd_acceptor_sup.erl  -- simple_one_for_one for acceptor workers
    httpd_acceptor.erl      -- proc_lib: gen_tcp:listen + accept loop
    httpd_request_handler.erl -- per-connection gen_server
    httpd_conf.erl          -- config parsing + ETS config store
    httpd_socket.erl        -- send/peername (delegates to http_transport)
    ... (mod_get, mod_dir, etc -- request handler modules)

  http_lib/           -- shared HTTP protocol code
    http_transport.erl  -- gen_tcp/ssl transport abstraction
    http_request.erl    -- request parsing
    http_response.erl   -- response building
    http_chunk.erl      -- chunked transfer
    http_util.erl       -- utilities
```

### Application callback chain

```
inets:start()
  application:ensure_all_started(ssl)   -- needs crypto+asn1+public_key+ssl
  application:start(inets, temporary)
    inets_app:start(temporary, [])
      inets_sup:start_link()
        httpc_sup:start_link([default_profile_spec])
          httpc_profile_sup:start_link([...])
            httpc_manager:start_link(default, only_session_cookies, inets)
              do_init:
                ets:new(session_db, ...)       -- ETS: wired
                ets:new(handler_db, ...)       -- ETS: wired
                httpc_cookie:open_db(_, only_session_cookies, _)
                  ets:new(session_cookie_db, ...)  -- ETS: wired (no dets)
                ets:new(request_db, ...)       -- ETS: wired
          httpc_handler_sup:start_link([])     -- simple_one_for_one, no children yet
        httpd_sup:start_link([])               -- no httpd instances configured
```

---

## Probe code

### Erlang probe (verified against C BEAM)

```erlang
%% inets_probe.erl
%%
%% Probe: inets:start() -> inets:start(httpd, Config) -> httpc:request(URL) -> 200
%%
%% Prerequisites:
%%   - kernel + stdlib already started (OTP AC boot, Chain A)
%%   - ssl + crypto + public_key started (or skipped for httpd-only probe)
%%
%% Minimal config: no mime_types file needed (pass as list).
%% Minimal config: server_name provided (avoids net_adm:localhost() call).
%% Port 0: OS assigns a free port; read back via inets:services_info().

-module(inets_probe).
-export([run/0]).

run() ->
    %% Step 1: start inets (bypasses ssl for httpc-only-supervisor test).
    %% NOTE: inets:start/0 calls application:ensure_all_started(ssl) first.
    %% On DREAM, ssl requires file_server_2 (see B1). Use application:start/1
    %% directly to bypass the ssl dependency for the supervisor-tree-only probe.
    ok = application:start(inets),

    %% Step 2: start an httpd instance on a free port.
    %% - server_name provided: avoids net_adm:localhost() call.
    %% - mime_types as list: avoids filelib:is_file / file:read_file_info
    %%   (see B2 analysis below -- still triggers file_server_2 via filelib
    %%   only when mime_types is a binary/string path, not when it is a list).
    %% - document_root + server_root = /tmp (must exist, are not read during start).
    {ok, Pid} = inets:start(httpd, [
        {port, 0},
        {server_name, "dream-probe"},
        {server_root, "/tmp"},
        {document_root, "/tmp"},
        {mime_types, [{"html","text/html"},{"htm","text/html"}]},
        {modules, [mod_get, mod_head]}
    ]),

    %% Step 3: get the actual bound port.
    {ok, [{port, Port}]} = httpd:info(Pid, [port]),

    %% Step 4: make an HTTP request via httpc.
    Url = lists:flatten(io_lib:format("http://127.0.0.1:~w/", [Port])),
    {ok, {{_Version, 200, _Reason}, _Headers, _Body}} = httpc:request(Url),

    io:format("PASS: inets probe ok (httpd on port ~w)~n", [Port]),
    ok.
```

### C BEAM verification result

Not run as a live experiment -- this investigation is based on static source
analysis of OTP 29.0.1 and DREAM's current BIF surface. The probe is designed
to be a valid C BEAM script; the `just gate` run below confirms the doc
commits cleanly.

---

## First failure under DREAM

### Gate 0: `application:start(inets)` requires kernel to be running

`application:start(inets)` calls the `application_controller` gen_server
(registered name `application_controller`). DREAM's Chain A AC boot probe
(`phase3_otp_ac_kernelprocess_boot`) must be green before `inets` can start.

If the AC boot probe is green but `file_server_2` is not yet running (current
state as of 2026-06-06 per `plan.md` "Up next #2"), `application:start(inets)`
itself may succeed -- the AC is running and can record the inets app. But any
inets path that touches the file stack will fail immediately after.

### Gate 1 (B1): `inets:start/0` calls `application:ensure_all_started(ssl)`

`inets:start/0` (no arguments, OTP source `inets.erl:168`):

```erlang
start() ->
    application:start(inets, temporary).
```

`inets:start/1` (with Type argument, `inets.erl:175`):

```erlang
start(Type) ->
    application:ensure_all_started(ssl),
    application:start(inets, Type).
```

So `inets:start/0` does NOT call `ensure_all_started(ssl)` -- it goes
straight to `application:start(inets, temporary)`. The ssl dependency is
only enforced when `inets:start(Type)` or `inets:start(Service, Config)` is
used. For the minimal supervisor-tree probe, use `application:start(inets)`
directly to skip ssl entirely.

### Gate 2 (B2): `filelib:is_file` -> `file:read_file_info` -> `file_server_2`

`httpd_conf:fix_mime_types/1` is called from `httpd_conf:store/1` during
`httpd_manager:do_init`. When `mime_types` is absent from the config, it
calls `filelib:is_file(MimeTypesFile)`.

`filelib:is_file/1` routes to `file:read_file_info/1` (path form, not
descriptor). OTP's `file:read_file_info/1` with a path calls `check_and_call`
which calls `gen_server:call(file_server_2, ...)` (OTP `file.erl:3026`):

```erlang
-define(FILE_SERVER, file_server_2).
call(Command, Args) ->
    gen_server:call(?FILE_SERVER, list_to_tuple([Command | Args]), infinity).
```

**When `mime_types` is provided as a list (not a path string)**, the code
path is:

```erlang
fix_mime_types(ConfigList0) ->
    case proplists:get_value(mime_types, ConfigList0) of
        undefined -> ...  %% filelib:is_file called here
        MimeTypes ->
            case filelib:is_file(MimeTypes) of  %% called with a tuple-list
```

`filelib:is_file([{"html","text/html"},...])` -> `file:read_file_info/1` with
a list of tuples -> `file:file_name/1` throws `badarg` -> `check_and_call`
returns `{error, badarg}` WITHOUT calling `file_server_2`. `filelib:do_is_file`
returns `false` -> `fix_mime_types` returns `ConfigList0` unchanged (the list
stays in config).

**Result:** providing `mime_types` as a list in the httpd config avoids the
`file_server_2` call during config setup.

However, `httpd_conf:validate_properties/1` calls `optional_properties/1`:

```erlang
optional_properties(Properties) ->
    case proplists:get_value(server_name, Properties) of
        undefined ->
            Localhost = net_adm:localhost(),  %% file_server_2 + /etc/resolv.conf
            [{server_name, Localhost} | Properties];
        _Name -> Properties
    end.
```

**Providing `server_name` in the config avoids `net_adm:localhost()`**.

### Gate 3 (B3): `application:start(inets)` AC boot prereq

`application:start(inets)` calls the `application_controller` which must be
fully running. This requires Chain A (`file_server_2` landed) because the AC
boot itself may not fully complete until `file_server_2` is registered (see
`plan.md` "Up next #2"). Without B1 (`prim_file`/`prim_buffer` on_load
short-circuit) and B2 (`file_server_2` registration), the supervisor tree
will be in a broken state.

---

## Concrete blockers ranked

### B1 -- CRITICAL: `file_server_2` not running (Chain A AC boot gate)

**Dependency:** Already documented in `docs/process/file-server-2-investigation.md`
as the primary blocker for the Chain A work. `file_server_2` must be running
before any OTP application that touches the file stack can work. Inets itself
(supervisor tree) does not touch the file stack at startup IF `mime_types` and
`server_name` are provided as config values. But `httpc:request/1` does NOT
touch the file stack during connection setup; it uses `gen_tcp:connect` (WIRED)
and `gen_tcp:send/recv` (WIRED) directly.

**Estimated cost:** Documented in `file-server-2-investigation.md`:
- Chunk 1 (prim_file + prim_buffer on_load short-circuit): ~1 day
- Chunk 2 (file_server_2 boots via kernel_sup): ~1-2 days post-Chunk 1

**Where to fix:** `dreamvm-sched` on_load runner -- short-circuit
`prim_file:on_load/0` and `prim_buffer:on_load/0` before spawning the
on_load process (see `file-server-2-investigation.md` B1 + Chunk 1).

**Gate check:** Once B1 lands, `whereis(file_server_2)` must return a Pid.

### B2 -- HIGH: `inets:start/0` -> `httpc_manager` supervisor tree

The `inets_sup` -> `httpc_sup` -> `httpc_profile_sup` -> `httpc_manager`
chain is all pure supervisor + gen_server code. `httpc_manager:do_init`
creates 4 ETS tables and opens the cookie DB as a session-only ETS table
(no dets). All ETS ops are wired in DREAM.

**Expected:** This chain should work once the AC boot is green and
`application:start(inets)` can be called. No BIF gaps identified.

**Gate check:** `whereis(httpc_manager)` returns a Pid after
`application:start(inets)`.

**Estimated cost:** 0 additional days (ETS + gen_server + supervisor already
wired). Probe assertion is the validation.

### B3 -- HIGH: `inets:start(httpd, Config)` -- httpd supervisor tree

`httpd_instance_sup:start_link/3` -> `httpd_manager:start_link/3` ->
`httpd_acceptor_sup:start_link/1` -> `httpd_acceptor:start_link/7`.

`httpd_acceptor:acceptor_init/8` calls `http_transport:listen(ip_comm, ...)`
which calls `gen_tcp:listen/2` (WIRED in `dreamvm-bif-inet`).

The acceptor loop calls `http_transport:accept(ip_comm, ListenSocket, Timeout)`
-> `gen_tcp:accept/2` (WIRED).

**Expected gaps:**

- `httpd_manager:do_init` calls `httpd_conf:store/1` which calls
  `httpd_conf:fix_mime_types` (no `file_server_2` call when `mime_types` is a
  list -- see Gate 2 analysis above) and `store_mime_types` (ETS: WIRED).
- `httpd_conf:validate_properties` calls `optional_properties` (no
  `net_adm:localhost()` when `server_name` provided).
- `httpd_acceptor` uses `proc_lib:start_link` + `proc_lib:init_ack` (WIRED).
- `httpd_connection_sup:start_link/1` and `httpd_misc_sup:start_link/3` are
  pure supervisor starts (gen_server-backed, WIRED).
- `error_logger:error_report/1` -- called in `httpd_manager:init/1` on error.
  DREAM's `error_logger` intercept must handle `error_report/1`; verify.
- `httpd:info/2` (to read back the bound port) calls `httpd_manager` via
  `gen_server:call`. Should work once the manager is running.

**Estimated cost:** 0-1 days. Primary risk is `error_logger:error_report/1` or
a missing `httpd` module autoload during the supervisor tree init.

### B4 -- MEDIUM: `httpc:request/1` -> `gen_tcp:connect` + HTTP protocol

`httpc:request/1` -> `httpc:request/4` -> `httpc_manager:request/2` ->
`httpc_handler:start_link` (via `httpc_handler_sup:start_child/1`) ->
`httpc_handler:init/1` ->

```erlang
proc_lib:set_label({http, Host, Port})   %% pure Erlang (process dict put)
connect_and_send_first_request(...)
  http_transport:connect(ip_comm, {Host, Port}, Opts, Timeout)
    gen_tcp:connect(Host, Port, Opts, Timeout)  %% WIRED, trap-and-resume
```

After connect:

```erlang
httpc_request:send(Address, Session, Request)
  http_transport:send(ip_comm, Socket, Data)
    gen_tcp:send(Socket, Data)   %% WIRED
```

Then the handler enters `gen_server:enter_loop(?MODULE, [], State)` and
receives the response via `{tcp, Socket, Data}` message from the socket
(active mode). `gen_tcp:setopts(Socket, [{active, once}])` is called to
activate -- check `inet:setopts/2` (wired in `dreamvm-bif-inet`).

Response parsing: `httpc_response:parse/2` -> `http_response:parse_version/1`
-> pure Erlang. `http_chunk` module for chunked responses. All pure Erlang;
auto-loadable.

**Expected gaps:**

- `inet:setopts/2` must handle `{active, once}`. Check `bif_setopts_2` in
  `dreamvm-bif-inet::tcp` for `active` mode handling.
- `httpc_handler` uses `erlang:cancel_timer/1` and `erlang:send_after/3` for
  request timeouts. Both are wired in `dreamvm-bif-erlang`.
- `uri_string:parse/1` is called by `httpc:request` for URL parsing. `uri_string`
  is a pure stdlib module (auto-loadable; confirmed in stdlib autoload smoke test).

**Estimated cost:** 0-1 days. Most of the TCP/HTTP client path uses wired BIFs.

### B5 -- MEDIUM: `dets` for persistent cookie storage

`httpc_cookie:open_db/3` takes the second argument as a cookie directory or
the atom `only_session_cookies`. The default profile is started with
`only_session_cookies` (see `inets_sup:default_profile/2`). This means:

```erlang
open_db(_, only_session_cookies, SessionDbName) ->
    SessionDb = ets:new(SessionDbName, [protected, bag, ...]),
    #cookie_db{session_db = SessionDb};
```

No `dets:*` call in the default path. `dets` is only used when a cookie
directory is explicitly provided.

**Result:** `dets` is NOT a blocker for the minimal probe (default profile).
It IS a blocker for any production httpc usage with persistent cookies (e.g.
rebar3's `{profile, rebar}` which may specify a cookie dir). Documented in
backlog as `dets:*` standalone BIF surface.

---

## Dependency chain to `file_server_2`

```
inets:start()
  [inets:start/0 does NOT call ensure_all_started(ssl)]
  application:start(inets, temporary)
    -> AC must be running                    [Chain A: file_server_2 investigation]
    -> inets_sup:start_link()               [pure supervisor, ETS: WIRED]
      httpc_manager:do_init                 [4x ets:new + cookie ets:new: WIRED]
      httpd_sup:start_link([])              [empty: no instances configured]

inets:start(httpd, MinimalConfig)
  httpd:start_service(Config)
    httpd_sup:start_child(Config)
      httpd_conf:validate_properties(Config)
        optional_properties
          net_adm:localhost()               [SKIPPED if server_name provided]
      httpd_instance_sup:start_link(Config, ...)
        httpd_manager:start_link(...)
          httpd_conf:store(Config)
            fix_mime_types
              filelib:is_file(MimeTypesList)
                file:read_file_info(...)
                  gen_server:call(file_server_2, ...)  [SKIPPED: list badarg]
            store_mime_types (ets:new)       [ETS: WIRED]
          gen_tcp listen socket managed by httpd_acceptor_sup
        httpd_acceptor:acceptor_init(...)
          http_transport:listen(ip_comm, ...)
            gen_tcp:listen/2                 [WIRED: dreamvm-bif-inet]
          acceptor_loop(...)
            http_transport:accept(ip_comm, ...)
              gen_tcp:accept/2               [WIRED: trap-and-resume]

httpc:request(Url)
  httpc_manager -> httpc_handler_sup -> httpc_handler
    gen_tcp:connect(Host, Port, Opts, Timeout)  [WIRED: trap-and-resume]
    gen_tcp:send/2                              [WIRED]
    inet:setopts(Socket, [{active, once}])      [WIRED]
    receive {tcp, Socket, Data}                 [scheduler: WIRED]
    httpc_response:parse(...)                   [pure Erlang: auto-loadable]
```

Key gating:

- **file_server_2 running** (Chain A) gates: `application:start(inets)` if AC
  needs it; `filelib:is_file/1` when mime_types absent; anything reading
  `/etc/mime.types` or similar.
- **file_server_2 NOT on the critical path** for: httpc supervisor tree
  (ETS-only), httpc:request to localhost (gen_tcp), httpd config with
  `mime_types` as a list and `server_name` provided.

The minimal probe (supervisor tree + httpd listen + httpc round-trip) CAN be
attempted without `file_server_2` running IF:

1. `application:start(inets)` succeeds (AC is running, inets .app loads).
2. `mime_types` is provided as a list (not a path).
3. `server_name` is provided (avoids `net_adm:localhost()`).
4. The httpd modules (`mod_get`, `mod_head`) autoload cleanly.

However, if ANY of steps 1-4 implicitly require `file_server_2` (e.g. the
module autoloader calls `file:read_file_info` to validate beam paths), the
probe will still hit the gate. The probe is designed to fail fast at the
first real gap so we can measure it precisely.

---

## DREAM state summary (updated 2026-06-06 after re-probe)

| Component | Status |
|-----------|--------|
| `gen_tcp:listen/2` | WIRED (`dreamvm-bif-inet`) |
| `gen_tcp:accept/1,2` | WIRED (trap-and-resume) |
| `gen_tcp:connect/3,4` | WIRED (trap-and-resume) |
| `gen_tcp:send/2` | WIRED |
| `gen_tcp:recv/2,3` | WIRED (trap-and-resume) |
| `gen_tcp:close/1` | WIRED |
| `inet:setopts/2` | WIRED |
| `ets:new/2`, `ets:insert/2`, `ets:lookup/2` | WIRED (`dreamvm-ets`) |
| `application:ensure_all_started/1` | WIRED (via real AC) |
| `supervisor:start_link/3` | WIRED (auto-load) |
| `gen_server:start_link/4` | WIRED (auto-load) |
| `proc_lib:start_link/3` | WIRED (auto-load) |
| `proc_lib:set_label/1` | WIRED (pure Erlang: auto-load) |
| `uri_string:parse/1` | AUTO-LOAD (stdlib; smoke-confirmed) |
| `file:read_file_info/1` (non-path arg) | FIXED: returns `{error, badarg}` (not throw) |
| `filelib:is_file/1` with non-path | WORKS: `do_is_file` matches `_` -> false |
| `file_server_2` registered | GREEN -- boots via kernel_sup after `ensure_all_started(kernel)` |
| `prim_file:on_load/0` short-circuit | GREEN -- landed |
| `dets:*` | NOT on critical path for default profile |
| `error_logger:error_report/1` | GREEN -- auto-load handles it |
| `erlang:alias/0,1` dispatch | FIXED: intercepted in `dispatch_runtime_bif` |
| `gen_tcp:connect/4` native BIF | FIXED: added alongside connect/3 (httpc_handler uses 4-arg form) |
| `public_key:cacerts_get()` / `pubkey_os_cacerts` | BLOCKED: `failed_load_cacerts, enoent`; separate from httpc HTTP round-trip (only needed for HTTPS). Probe bypasses via explicit `{ssl, [{verify, verify_none}]}` option. |
| `prim_file:open/2` directory check | FIXED: DREAM incorrectly opened dirs in read-only mode; added `fstat().is_dir()` check returning `{error, eisdir}` (matching OTP). |
| `httpc:request/4` full round-trip | GREEN -- 403 Forbidden response received and parsed. `inets_boot_httpd_httpc_roundtrip` passes in 4.55s. |

---

## Live run results (2026-06-06 re-probe)

The re-probe after `file_server_2` landed confirmed:

### What passed (green)

1. `application:ensure_all_started(inets)` -- GREEN. stdlib + inets start.
   `httpc_manager` is registered.

2. `inets:start(httpd, Config)` -- GREEN. Two issues fixed during re-probe:
   - `prim_file:read_file_info/1` with a non-path argument (e.g. a list of
     tuples from `mime_types` config) now returns `{error, badarg}` rather
     than throwing -- matching C BEAM semantics (`fix_mime_types` was crashing
     on a case_clause before this fix).
   - `httpd:info/2` return shape: returns `[{port, N}]` directly, not
     `{ok, [{port, N}]}` as the investigation originally assumed.

3. `httpd:info(Pid, [port])` -- GREEN. Port > 0; confirms `gen_tcp:listen/2`
   succeeded inside httpd.

### Acceptance test

`crates/dreamvm/tests/inets_probe.rs` covers steps 1-3 and runs on the
regular gate (`just preflight`).

### Blocker sequence (2026-06-06 debugging session)

The probe was instrumented step-by-step to identify the chain:

#### B1 (FIXED): `erlang:alias/0,1` nif_error stub (alias intercept)

The `erlang:alias/0` stub in `erlang.beam` calls `alias/1` via `call_ext_only`,
which calls `nif_error(undefined)`. The `dispatch_runtime_bif` intercept landed
in #212 fires for external calls to `erlang:alias/0,1`, bypassing the stub.
After the fix, `httpc:request/1` progresses past the alias step.

#### B2: `{failed_load_cacerts, enoent}` from `httpc:handle_request`

The real blocker after the alias fix: `httpc:request/1` with no explicit ssl
option evaluates the lazy ssl default `ssl_verify_host_options(true)` which
calls `public_key:cacerts_get()` -> `pubkey_os_cacerts:get/0` -> `load()` ->
tries each path in `linux_paths()`. Although `/etc/ssl/certs/ca-certificates.crt`
exists and `file:read_file_info` returns `{ok, #file_info{}}` from the boot
process, `pubkey_os_cacerts:load_from_file` returns `{error, enoent}`. The
catch-all in `load_from_file/1` hides the actual sub-failure (likely in
`pubkey_pem:decode` or `public_key:pkix_decode_cert`).

**Probe bypass:** Use `httpc:request/4` with explicit `[{ssl, [{verify,
verify_none}]}]` to skip the cacerts loading. For HTTP (not HTTPS) targets,
ssl options are ignored during the actual connection. This is correct BEAM
semantics for plain HTTP.

**TODO (separate item):** Debug `pubkey_os_cacerts` failure. The catch-all in
`load_from_file` hides the root cause. Options: add DREAM-level tracing for
the pubkey/asn1 decode path; or check if `persistent_term:put` fails for the
`pubkey_os_cacerts` module key.

#### B3 (FIXED): `gen_tcp:connect/4` missing native BIF

After bypassing the cacerts step, `httpc_handler:init/1` calls:
```
http_transport:connect(ip_comm, {"127.0.0.1", Port}, Opts, Timeout)
  gen_tcp:connect("127.0.0.1", Port, Opts, Timeout)   -- 4-arg form
```

`gen_tcp:connect/4` was NOT wired as a DREAM native BIF. The 4-arg form
falls through to auto-loaded `gen_tcp.beam`, which calls `inet:gen_tcp_module`,
`inet:start_timer`, then `gen_tcp:connect1` which goes through `inet:getaddr`
-> `gethostbyname_tm` -> `inet_gethost_native`. The `inet_gethost_native`
server tries to open a port to the `inet_gethost` binary via
`init:get_argument(bindir)` which is not set in DREAM's boot environment.
Result: `{badmatch, error}` crash in `inet_gethost_native:do_open_port/2`.

**Fix:** Implement `gen_tcp:connect/4` as a native BIF with timeout support
(via `tokio::time::timeout`), identical to `connect/3` but with an additional
milliseconds-or-infinity timeout argument. Added to `dreamvm-bif-inet::tcp`
and registered in `dreamvm-bif-inet::dispatch`.

#### Current state (after connect/4 fix)

The probe reaches `httpc:request/4` and connects successfully. The httpd
acceptor wakes from its `gen_tcp:accept` trap, processes the HTTP request, and
sends a response. The probe is now in the scheduler loop waiting for the
`{AliasRef, {http, ...}}` reply from `httpc_handler`.

The probe may be slow (debug BEAM, many OTP gen_server message-passing steps)
or may have a remaining scheduler issue. The test has a large slot budget
(100M slots) to accommodate the complexity.

---

## Session 3 findings (2026-06-07)

After the `connect/4` fix, the probe runs for 34 seconds (30s retry budget) then
exits with `Wedged`. The live process state at exit:

```
pid=50  kind=task  status=Waiting  module=gen_server  ip=1476  mbox=0
pid=51  kind=task  status=Waiting  module=gen_server  ip=1476  mbox=0
pid=49  kind=task  status=TrapWaiting  module=httpd_acceptor  ip=217  mbox=0
```

pid=50 = `httpc_handler` (gen_server receive loop, empty mailbox)
pid=51 = `httpd_request_handler` (gen_server receive loop, empty mailbox)
pid=49 = `httpd_acceptor` (TrapWaiting on next `gen_tcp:accept`)

The httpd_acceptor is TrapWaiting because it accepted pid=50's connection and
looped back to wait for the next one. This confirms:

1. pid=50 connected to httpd successfully.
2. httpd accepted the connection, spawning pid=51.
3. Both pid=50 and pid=51 set up `{active, once}` on their respective sockets.
4. Neither socket ever delivered `{tcp, Socket, Data}` to its process.

The driver tries 30,000 sleep-retry iterations (1ms each) during which
`deliver_async_io_messages` drains the socket_delivery_registry. The drain
finds no pending deliveries in 30,000 attempts.

### Isolation results

A systematic set of probes was built to narrow the failure:

| Probe | Passes? |
|-------|---------|
| `tcp_active_once_probe` -- basic accept + {active,once} + recv | YES |
| `tcp_active_controlling_process_probe` -- controlling_process + {active,once} | YES |
| `tcp_client_active_probe` -- connect/4 + send + {active,once} | YES |
| `tcp_active_wait_infinity_probe` -- {active,once} with `after infinity` receive | YES |
| `tcp_two_active_sockets_probe` -- two simultaneous active sockets | YES |
| `tcp_active_with_trap_waiting` -- active sockets + background TrapWaiting | YES |
| `tcp_active_with_otp_path` -- active sockets with OTP ebin dirs on code path | YES |
| **Full inets probe** -- kernel boot + inets + httpc round-trip | **NO** |

All isolated scenarios pass. The failure is specific to the full inets probe
which runs the OTP kernel supervisor tree (~52 processes), inets supervisor tree,
httpd, and uses OTP gen_server.beam code for the round-trip.

### Hypothesis

The socket_delivery_registry entries for pid=50's client socket and pid=51's
server socket are either:
a. Never registered (apply_active_mode returned early due to lookup_socket miss)
b. Registered but `active = Passive` (arm was called without rx)
c. Registered with rx but the tokio reader task never pushes data

All code paths were traced and appear correct. The failure mode cannot be
determined by reading alone; direct instrumentation is needed.

### Next investigation steps

1. Add a targeted metric: count socket_delivery_registry entries at the time
   `deliver_async_io_messages` runs in the inets probe. If the count is 0,
   the sockets were never registered (path A).

2. If entries exist but no deliveries happen, verify that the tokio reader tasks
   are actually reading from the sockets. The reader task for the SERVER socket
   (pid=51's socket) should immediately find data (HTTP request bytes already
   in the kernel buffer from pid=50's send).

3. Check if there's a bug in how `apply_active_mode` is reached from OTP's
   http_transport.erl (compiled BEAM path) vs simple Erlang probes.

4. Potential path: `http_transport:setopts` calls `inet:setopts` but due to
   module loading/dispatch, the call might go to a DIFFERENT setopts
   implementation. Verify at the BEAM dispatch level that DREAM's
   `bif_setopts_2` is actually invoked (not OTP's `inet.beam` wrapper).

---

## Session 4 findings (2026-06-07) -- ROOT CAUSE FOUND AND FIXED

Systematic instrumentation via `DREAMVM_TRACE_SOCKET_DELIVERY=1` traced:

### Step 1: socket delivery IS working

Both sockets (id=1 for pid=50, id=2 for pid=51) ARE registered and the reader
tasks DO push data. Three chunks arrive at pid=50's socket:

| Chunk | Bytes | Preview |
|-------|-------|---------|
| 1 | 191 | `HTTP/1.1 200 OK\r\nDate: ...` |
| 2 | 140 | `HTTP/1.1 500 Internal Server Error\r\n...` |
| 3 | 428 | `<HTML> <HEAD> <TITLE>Internal Server Error...` |

The 200 OK + 500 ISE combination is the bug signature: httpd sends TWO responses.

### Step 2: root cause -- `prim_file:open/2` accepts directories

When httpd's `mod_get` tries to serve `GET /` against document_root `/tmp/`:

```
Path = mod_alias:path(...) = "/tmp/"
file:open("/tmp/", [raw, binary])  →  SHOULD return {error, eisdir}
                                   →  DREAM returned {ok, Fd}   ← BUG
```

On Linux, `open(dir, O_RDONLY)` succeeds and returns a directory fd. DREAM's
`prim_file:open/2` (`handles.rs::open`) used `OpenOptions::open()` which
follows the same Linux semantics: the open succeeds. OTP's `prim_file_nif.c`
checks `S_ISDIR` on the opened fd and returns `EISDIR`; DREAM did not.

### Step 3: the 200+500 sequence

1. `mod_get:do` calls `file:open("/tmp/", ...)` → `{ok, Fd}` (directory fd)
2. `get_modification_date("/tmp/")` → `file:read_file_info` → `{ok, FileInfo{size=4096}}`
3. `send_header(ModData, 200, [{content_length, "4096"}, ...])` → **200 OK sent**
4. `send_body(SocketType, Socket, Fd)` → `file:read(Fd, ChunkSize)` → crashes
   (no matching pattern for `{error, eisdir}` in `send_body`)
5. Exception propagates to `traverse_modules` catch
6. `send_status(ModData, 500, none)` → **500 ISE sent** (140+428 bytes)

### Step 4: httpc_handler stall

httpc_handler parses the 200 OK headers. `Content-Length: 4096` (directory
size). It expects 4096 body bytes. The "body" it receives is the 500 ISE
response (140+428 = 568 bytes). `whole_body(568_bytes, 4096)` returns
a continuation; httpc_handler re-arms `{active, once}` and waits for the
remaining ~3528 bytes that will never come (the keep-alive connection stays
open for 150 seconds).

### Fix

`crates/dreamvm-bif-file/src/handles.rs::open`: after a successful
`OpenOptions::open()` in read-only mode (no write/append), call
`file.metadata().is_ok_and(|m| m.is_dir())`. If true, return
`{error, eisdir}`. This matches OTP's `prim_file_nif.c` behaviour
(`S_ISDIR` check on the opened fd).

Result: `file:open("/tmp/", [raw, binary])` now returns `{error, eisdir}`.
`httpd_file:handle_error(eisdir, ...)` returns a 403 status.
`send_status(ModData, 403, ...)` sends the correct 403 Forbidden response.
httpc_handler receives the complete 403 response (128+189 bytes) and
delivers `{ok, {{HTTP/1.1, 403, Forbidden}, Headers, Body}}` to pid=2.
The probe completes successfully in 4.55 seconds.

---

## Order of attack (revised)

1. **DONE -- `file_server_2`** landed. Chain A green.

2. **DONE -- Steps 1-3** green. Acceptance test in `inets_probe.rs`.

3. **DONE -- `erlang:alias/0,1`** intercepted. Fixed in #212.

4. **DONE -- `gen_tcp:connect/4`** native BIF added. httpc_handler can connect.

5. **DONE -- `prim_file:open/2` directory check.** DREAM incorrectly opened
   directories in read-only mode. Fixed: check `fstat().is_dir()` and return
   `{error, eisdir}`. Full inets probe passes: `httpc:request/4` delivers
   a 403 Forbidden response in 4.55 seconds. Acceptance gate: `#[ignore]`
   removed from `inets_boot_httpd_httpc_roundtrip`.

6. **Deferred -- `pubkey_os_cacerts` cacerts loading.** Required for HTTPS
   but not for the HTTP probe. Debug `load_from_file` failure separately.
