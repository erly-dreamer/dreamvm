# Phoenix Feature Investigation -- Empirical Loop

<!-- STATUS: PARTIAL -->
<!-- Much of this doc's "not yet covered" list has been addressed:
     - Telemetry per-span: commit "test(phoenix): session cookie probe +
       telemetry attach_many probe" confirmed attach_many + execute work.
     - Session cookie round-trip: same commit.
     - Phoenix.Tracker name-registration race: CLOSED by "sched: close
       tracker-noproc race via front-of-queue spawn ordering".
     Still open: Phoenix Channels raw WS probe (no acceptance test);
     Ecto/DBConnection (no fixture); code_change/3 callback dispatch
     (backlogged). The priority ranking at the bottom remains partially
     valid but items 2 and 4 are now closed. -->
<!-- Groomed: 2026-06-13 -->

**STATUS: PARTIAL (verified current with partial closures)**

Several items from this investigation have landed since writing:
- Telemetry `attach_many/4` + per-span execute: proven in acceptance.
- Session cookie round-trip: proven.
- Tracker name-registration race: fixed by front-of-queue spawn ordering.

Open gaps: Phoenix Channels raw WS probe (no acceptance test), Ecto +
DBConnection (no fixture, `:ecto_sqlite3` out of scope), `code_change/3`
callback dispatch (backlogged). The priority ranking at the bottom remains
a valid guide for the remaining open items; items 2, 3, and 4 are now
closed.

---

Research session: 2026-06-06.
Purpose: identify Phoenix features not yet acceptance-tested and
map their substrate dependencies on DREAM.

---

## What the acceptance harness already covers

The existing suite (`dreamvm-acceptance/tests/cluster.rs`,
`crates/dreamvm/tests/phase6_3_liveview_mount.rs`) proves:

- 3-node TLS dist cluster formation + crash handling.
- Phoenix.Endpoint (Bandit HTTPS, TLS handshake) per node.
- HTTP GET `/` through Bandit + Plug pipeline + Phoenix.Router.
- LiveView static render (200 with `id="counter"` mount marker).
- LiveView WebSocket upgrade + `phx_join` / `phx_reply ok` handshake.
- Phoenix.PubSub cross-node broadcast (counter increment diff).
- Phoenix.Presence cross-node join diff (user roster spread across nodes).
- Rolling hot reload via `code:load_file` while WS sessions are held.
- `telemetry:attach/4` + `telemetry:execute/3` via native dispatch
  (no-op intercepts dropped; apply_fun trap+resume substrate proven).
- `tprof` end-to-end: `trace:session_create` + `call_count` global
  counters + OTP-shape `{call_count, TraceInfo}` result.

The acceptance app uses `Plug.Session` with `:cookie` store + signing
salt already (see `router.ex:18`), so the cookie-parsing path is
exercised on every LiveView mount. It is not separately asserted.

---

## Features NOT yet covered + substrate analysis

### 1. Phoenix Channels (raw WebSocket, not LiveView)

**Status: partial -- WS upgrade substrate proven, Channels protocol not tested.**

The `g1b_liveview_mounts_over_https` test proves `/live/websocket`
upgrade + `phx_join` on the LiveView socket. Phoenix Channels
(`Phoenix.Channel`) use the same WebSocket transport and Phoenix
channel protocol (V2 JSON 5-tuple), but route through a user-defined
`MyChannel` module rather than LiveView's managed state machine.
No acceptance probe exercises a raw Channel join.

DREAM substrate coverage:
- WebSocket frame handling: covered (Bandit + `dreamvm-bif-ssl`).
- Phoenix channel protocol framing: covered implicitly by the LV join.
- `Phoenix.Channel` `join/3` + `handle_in/3` dispatch: not tested.
  These are plain `GenServer`-like callbacks; no new BIF surface
  expected, but the dispatch path is unverified.

Blocking gaps: none identified at the BIF layer. The likely failure
mode is a subtle match-spec or `GenServer.call` dispatch gap
surfacing in `Phoenix.Channel.Server`.

Recommended probe: add a minimal `UserSocket` + `RoomChannel` module
to the acceptance app; probe a `phx_join` on topic `"room:lobby"` and
a `phx_event "shout"` round-trip. One test, no cluster required.

OTP source: `lib/phoenix/lib/phoenix/channel/server.ex` (Phoenix 1.7).

---

### 2. Sessions (Plug.Session + signed cookies)

**Status: partial -- cookie store path exercised, no explicit assertion.**

`Plug.Session` with `:cookie` store is already wired in the acceptance
router (`signing_salt: "acceptance"`). The LiveView mount reads the
session via `conn.private[:plug_session]`. The underlying signing path
goes through `Plug.Crypto.MessageVerifier` which calls
`crypto:mac(hmac, sha256, key, data)` -- this BIF is implemented in
`dreamvm-bif-crypto/src/mac.rs`.

What is NOT tested: signed cookie verification on a return request
(the harness sends `GET /` without a cookie jar, so the session is
always fresh). Plug.Session also supports `:ets` and `:cookie` stores
with encrypted cookies (`Plug.Crypto.MessageEncryptor`), the latter
requiring `crypto:one_time/4` with `aes_128_gcm` -- wired in
`dreamvm-bif-crypto/src/cipher.rs`.

Blocking gaps: none at BIF level for `:cookie` store + HMAC signing.
Encrypted cookie store would exercise `crypto:one_time_aead/6`
(wired). Full round-trip cookie parsing not asserted.

Recommended probe: add `Plug.Test.init_test_session/2` + session
read/write round-trip in the acceptance router; assert the same
session value arrives on a second request carrying the signed cookie.

OTP source: `lib/plug/lib/plug/session/cookie.ex` (Plug 1.x).

---

### 3. Ecto + DBConnection (PostgreSQL or SQLite)

**Status: blocked -- no Postgres/SQLite wire protocol speaker in DREAM.**

Ecto + DBConnection require:

1. A driver NIF (`:postgrex` uses a pure-Elixir driver over
   `gen_tcp`/`:ssl`; `:ecto_sqlite3` uses a C NIF).
2. TCP + TLS client sockets for the Postgres wire protocol.
   `dreamvm-bif-inet` + `dreamvm-bif-ssl` implement `gen_tcp:connect`
   + `ssl:connect` (trap+resume path). The SSL client cert path landed.
3. `DBConnection` connection pooling (`:gen_statem` callbacks).
   DREAM runs `gen_statem.beam` through interp; no new BIFs needed.
4. For `:ecto_sqlite3`: C NIF ABI. DREAM has no C NIF loader; this
   is v0.6-OUT (multi-tenant / NIF isolation is out of scope).

For `:postgrex` (pure Elixir driver), the TCP client path is wired.
The practical blocker is the Postgres wire protocol start-up sequence
exercising SSL negotiation with a real Postgres server, which has
not been tested. No acceptance fixture covers this path at all.

Blocking gaps:
- No acceptance fixture with Ecto / DBConnection.
- `:ecto_sqlite3` blocked on C NIF ABI (v0.6-OUT per stewardship).
- `:postgrex`: TCP/SSL client likely functional; untested under
  `DBConnection` checkout/checkin + `gen_statem` pooling callbacks.
- `erlang:system_info(creation)` gap (noted in backlog) affects any
  cross-node pool coordinator.

Recommended probe: add a `:postgrex` probe to the acceptance app
(behind an env var skip when `DATABASE_URL` is absent) that opens a
connection, runs `SELECT 1`, and closes. No Ecto schema required.

OTP source for DBConnection gen_statem usage:
`lib/db_connection/lib/db_connection/connection.ex`.

---

### 4. Telemetry deep dive (handlers firing on every span)

**Status: proven for basic attach + execute; span-level coverage incomplete.**

`telemetry_handler_fires_via_native_dispatch` proves that
`telemetry:attach/4` inside a `lists:foreach` closure works and
`telemetry:execute/3` delivers to the handler. The apply_fun
trap+resume substrate is confirmed.

What is NOT tested: Phoenix/Bandit telemetry span events (e.g.
`[:bandit, :request, :stop]`, `[:phoenix, :router_dispatch, :stop]`,
`[:phoenix, :live_component, :handle_event]`). These fire on every
request through real Bandit HTTP handling and involve multiple nested
`:telemetry.span/3` calls.

The `telemetry.span/3` path calls `telemetry:execute/3` twice (start
+ stop) and involves `System.monotonic_time/1` which routes through
`erlang:monotonic_time/1` (implemented). `:telemetry_poller` default
`vm_measurements/0` calls `memsup:get_system_memory_data/0` +
`cpu_sup:avg1/0` -- the `:os_mon` application (backlogged, depends on
`open_port({spawn_executable, ...})`).

Blocking gaps:
- `:os_mon` dependency for `:telemetry_poller` VM metrics (backlogged).
- `apply_fun` external-fun trap path for `ets:foldl` multi-item case
  (noted in plan.md landmines) could affect `telemetry:detach_many`.
- No per-span event assertion in acceptance harness.

Recommended probe: add a `:telemetry.attach_many/4` call covering
`[:bandit, :request, :stop]` before issuing `GET /`; assert the event
fires with a non-zero `:duration` measurement. This would be the
first per-span verification and would catch the `ets:foldl` landmine
if it affects `telemetry_handler_table` lookups.

OTP source: `lib/telemetry/src/telemetry.erl`, `span/3`.

---

### 5. Phoenix.Tracker (cluster-shared key-value)

**Status: partial -- Tracker boots and the Shard race is known, not fixed.**

`Phoenix.Tracker` (cross-node CRDT key-value store, used by Presence
internally) is exercised in the Presence cross-node test. The Presence
diff crosses the cluster confirming Tracker replication works.

The known gap: `Phoenix.Tracker.Shard` name-registration timing race
in the 3-daemon cluster (documented in
`docs/process/tracker-noproc-investigation.md`). DREAM's process
registry makes the name visible after the supervisor's `start_link`
return but before the child's `init/1` return, later than C BEAM.
The retry loop in `cluster.rs` works around this; it is not fixed.

No acceptance probe exercises Tracker's `update/4`, `get_by_key/3`,
or `list_by_topic/2` APIs directly. The only coverage is via Presence.

Blocking gaps:
- Name-registration timing race (`tracker-noproc-investigation.md`).
  Fix: ensure DREAM's `GenServer.start_link` name registration is
  visible synchronously on `init/1` return, matching OTP
  `gen_server.erl:init_it/6`.
- No direct Tracker API probe.

Recommended probe: add a `Phoenix.Tracker` update/get round-trip test
(call `Tracker.update/4` on n1, assert `Tracker.list/2` on n2 sees it
within 5s). This would pin the Tracker CRDT replication path
independently from Presence.

OTP source for GenServer name registration timing:
`lib/stdlib/src/gen_server.erl:init_it/6` + `proc_lib:init_p/5`.

---

### 6. Hot reload (code:load_file + file watching)

**Status: partial -- code:load_file round-trip proven; file watcher not tested.**

`g1b_rolling_reload_keeps_sessions` proves:
- `code:load_file(Module)` returns `{:module, _}` on a running node.
- The WS session survives the reload.
- The LiveView process continues handling events post-reload.

What is NOT tested:
- `code_change/3` callback dispatch on an upgraded gen_server
  (backlogged as "code_change/3 callback invocation in hot reload").
- File system watcher (`fs` hex package or `inotifywait`) triggering
  automatic recompile + reload (this is a dev-mode Mix feature, not
  acceptance-harness scope).
- `code:atomic_load/1` cluster-wide atomicity (documented in backlog;
  current semantics are single-node).
- Rollback on a load failure (`:code.load_file` returns `{:error, _}`
  path not exercised).

Blocking gaps:
- `code_change/3` callback dispatch: backlogged. Requires `sys` module
  system-message dispatch to call the `code_change/3` callback on the
  gen_server process.
- `code:atomic_load/1` cross-node semantics: backlogged.
  `sync_nodes` wired; 2PC path documented but not built.

Recommended probe: add a `gen_server`-based `CounterServer` to the
acceptance app; reload it while a client has an open `sys:get_state/1`
call in flight; assert the `code_change/3` callback fires and state
migrates. This is the missing hot-upgrade integration test.

OTP source: `lib/stdlib/src/gen_server.erl:system_code_change/4`.

---

## Priority ranking for next acceptance probes

1. **Phoenix Channels raw WS probe** -- no blocking substrate gap
   identified; high signal at low cost. Verifies the channel dispatch
   path shared with LiveView but not separately tested.

2. **Telemetry per-span probe** -- surfaces the `ets:foldl` landmine
   and validates `telemetry.span/3` end-to-end. Required before
   `:telemetry_poller` work.

3. **Session cookie round-trip** -- BIF surface is in hand; the
   assertion gap is purely at the test layer. One test closes the
   signed-cookie verification path.

4. **Tracker direct API probe** -- pins Tracker CRDT independent of
   Presence; prerequisite to fixing the name-registration race
   confidently.

5. **`code_change/3` callback dispatch** -- needs substrate work
   (`sys` message chain); high value for the hot-upgrade story.

6. **Ecto + DBConnection** -- `:postgrex` is likely workable once
   a test fixture is in place; `:ecto_sqlite3` is blocked on NIF ABI
   (v0.6-OUT).

---

## OTP + Phoenix source citations

- Phoenix channel server: `lib/phoenix/lib/phoenix/channel/server.ex`.
- Plug.Session cookie store: `lib/plug/lib/plug/session/cookie.ex`.
- Plug.Crypto.MessageVerifier: `lib/plug_crypto/lib/plug_crypto/message_verifier.ex`.
- DBConnection pool: `lib/db_connection/lib/db_connection/connection.ex`.
- Telemetry span: `lib/telemetry/src/telemetry.erl`, `span/3` (OTP source mirror).
- GenServer name registration timing: OTP `lib/stdlib/src/gen_server.erl`, `init_it/6`.
- `code_change/3` dispatch: OTP `lib/stdlib/src/gen_server.erl`, `system_code_change/4`.
- OTP source tree: `~/github/erlang/otp/` (pinned OTP 29.0.1 per `mise.toml`).
