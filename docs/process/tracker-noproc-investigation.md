# Phoenix.Tracker.Shard noproc Race -- Investigation Findings

<!-- STATUS: CLOSED -- workaround removed -->
<!-- Groomed: 2026-06-13. Re-confirmed + workaround removed: 2026-06-27. -->

**STATUS: CLOSED (the retry workaround has been removed)**

The race is closed and the masking workaround is gone. Two later
cross-scheduler signal/wakeup fixes were the genuine root-cause closure:
the registering child (`gen:register_name` -> `erlang:register/2`) and the
arriving caller (`GenServer.call(shard_name, ...)`) live on different
schedulers, so the noproc/registration window was a *cross-scheduler*
signal-delivery gap. The fixes -- immediate cross-scheduler `noproc` DOWN
delivery, and waking a timer-parked scheduler on the cross-scheduler inbox
notify -- close it. (The earlier "front-of-queue spawn ordering" change
narrowed the window but the retry budget was still standing.)

The `get_with_retry` settle-and-retry helper in `cluster.rs` (the
load-bearing mask) has been **deleted** and replaced with `get_once`: an
endpoint-readiness gate plus exactly one GET, no settle, no retry. If the
race ever regresses, the first GET fails and the test surfaces it instead
of papering over it.

Validation (2026-06-27, clean env, OTP 29.0.1): the 3-daemon cluster
acceptance is deterministically green WITHOUT the workaround -- the first
GET returns 200 on its own attempt across many repeat runs, with zero
`noproc`, zero Tracker.Shard exits, and zero retries fired. (Removing the
per-mount settle did reduce an *incidental* cross-node pg-subscription
propagation margin that the PubSub/Presence cross-node tests relied on;
those tests now size that distributed-propagation window explicitly --
a separate, legitimate concern, not the Tracker race.)

Investigation body below is preserved as archaeology explaining the race
mechanism.

---

Backlog entry: "Cluster ops" section, `Phoenix.Tracker.Shard noproc race in 3-daemon cluster`
  (#tr-1 / #tr-2).

---

## Summary

The `:noproc` crash in the 3-daemon acceptance cluster is a DREAM-side name-registration
timing gap, not a Phoenix bug. `Phoenix.Tracker.Shard` registers its GenServer name during
`start_link`, but DREAM's process registry makes that name visible to `Process.whereis/1`
slightly later than C BEAM does -- after the supervisor's `start_link` return and before
the child's `init/1` return have been fully propagated into the name table. A caller that
arrives in that window (via `Presence.list/1` -> `Tracker.list/2` -> `Shard.list/2` ->
`GenServer.call(shard_name, ...)`) gets `noproc` because the name does not yet resolve.

---

## Reproduction (the failing path)

1. Three DREAM daemons boot. Each starts the Phoenix supervision tree via
   `application:ensure_all_started(dream_acceptance)`.
2. Dist connections establish between daemons, which triggers `Phoenix.PubSub.PG2`'s
   pg join fanout. This causes cross-node `{:forward_to_local, topic, msg, dispatcher}`
   messages to arrive at each daemon's `PG2Worker` process.
3. `PG2Worker.handle_info` calls `Phoenix.PubSub.local_broadcast`, which dispatches
   to local `Registry` subscribers. Each `Tracker.Shard` subscribed to
   `"phx_presence:#{shard_name}"` receives an inbound `:heartbeat`-variant message.
4. Concurrently, the first HTTP request arrives. `Phoenix.Presence.list/1` resolves to
   `Phoenix.Tracker.list(tracker_name, topic)`, which calls:
   `Shard.name_for_topic(tracker_name, topic, pool_size(tracker_name))` to compute the
   shard atom (e.g. `MyApp.Presence_shard0`), then `GenServer.call(shard_name, {:list, topic})`.
5. If step 4 races the window where the shard's name has not yet been inserted into
   DREAM's local name table, `GenServer.call` raises `{:noproc, {GenServer, :call, [shard_name, ...]}}`.
6. The exception propagates up through the LiveView `mount/3` callback, crashing Bandit's
   connection handler. Bandit returns no response bytes (0-byte response).

The existing retry loop in `crates/dreamvm-acceptance/tests/cluster.rs` (lines 82-181)
papers over this by retrying the GET up to 4 times with 6-second spacing, waiting for the
shard to finish registering before the first request is served.

---

## Diagnosis

### Where the race lives in DREAM

GenServer name registration in OTP (C BEAM) happens inside `gen_server:init_it/6`:

```erlang
%% lib/stdlib/src/gen_server.erl -- init_it/6
init_it(Starter, self, Name, Mod, Args, Options) ->
    init_it(Starter, self(), Name, Mod, Args, Options);
init_it(Starter, Parent, Name0, Mod, Args, Options) ->
    Name = gen:register_name(Name0, self()),
    ...
    case catch Mod:init(Args) of
        {ok, State} ->
            proc_lib:init_ack(Starter, {ok, self()}),
            loop(Parent, Name, State, Mod, infinity, HibernateAfterTimeout, Debug);
```

`gen:register_name` is called before `Mod:init/1`. That means on C BEAM, by the time
`proc_lib:init_ack` fires (which unblocks the parent supervisor's `start_link` call),
the name is already in the global name table and immediately visible to any caller
with a handle to that atom.

In DREAM, `gen_server`'s `init_it` path executes Erlang bytecode. The BEAM opcode
sequence that drives `gen:register_name` -> `erlang:register/2` runs inside the
interpreter. The name is installed in DREAM's `ProcessRegistry` by the
`bif_register` BIF. However, the process scheduling granularity means that a Rust-
side task (Bandit's connection handler, which lives on Tokio) can be scheduled and
complete a `GenServer.call` to the atom name between when the supervisor's Erlang
process is unblocked and when the new child's `erlang:register/2` BIF has actually
committed to the process table. Specifically:

- DREAM's scheduler processes spawn intents and BIF calls in scheduler ticks.
- The supervisor's tick that processes `proc_lib:init_ack` may return from `start_link`
  before the spawned child's tick that runs `erlang:register/2` has been scheduled.
- At that exact moment, `Process.whereis(shard_name)` returns `nil`.

This is a scheduler-ordering gap, not a logical mistake in either Phoenix or DREAM.
On C BEAM it does not occur because `erlang:register/2` in `gen:register_name` is
called synchronously in the child process before `init_ack` fires (same Erlang process,
no tick boundary).

### Why cross-node heartbeat traffic triggers it

The three-daemon scenario is worse than a single daemon because:

1. Cross-node pg join messages arrive immediately after dist connections establish (< 1s).
2. These messages cause `PubSub.local_broadcast` dispatches to every Registry subscriber.
3. Any subscriber that is itself still booting (shard 0 is in mid-`init/1`) must handle
   messages already in its mailbox.
4. The supervisor, having returned from `start_link`, is free to start the next child.
   A concurrent Erlang process (LiveView socket handler) can reach the name table before
   the child has called `erlang:register/2`.

In single-daemon mode (no dist surface) or in `start_single_daemon_with_acceptance_app`,
the absence of cross-node pg traffic means the shard's init phase completes well before
any caller arrives.

### Why `max_restarts: pool_size * 2, max_seconds: 1` triggers the crash loop

`Phoenix.Tracker` supervisor spec (tracker.ex line 351-355):

```elixir
opts = [
  strategy: :one_for_one,
  max_restarts: pool_size * 2,
  max_seconds: 1
]
```

Each `noproc` exception that escapes the shard process (or any process that calls into it
and is linked) can cause the shard to exit abnormally. With `pool_size = 1`, the supervisor
allows 2 restarts per second. In high-heartbeat-traffic scenarios (3 daemons all connecting
at once), the shard can restart faster than it can register its name, producing an observable
crash-and-restart loop. Once the dist traffic settles, the shard completes init successfully
and the cluster stabilizes.

### The `subscribe(pubsub_server, namespaced_topic, link: true)` path

`Shard.init/1` (shard.ex line 126) calls `Phoenix.PubSub.subscribe/3` with `link: true`.
In the current `phoenix_pubsub` implementation (pubsub.ex line 204-208), `subscribe/3`
calls `Registry.register(pubsub, topic, opts[:metadata])` -- the `:link` key is passed as
part of `opts` but `opts[:metadata]` extracts only the metadata field; `:link` is silently
ignored. This means the shard is NOT process-linked to the PubSub `Registry` via the
subscribe call. The shard's `trap_exit: true` + `{:EXIT, pid, _}` handler (shard.ex
line 217) fires only for pids the shard itself linked via `Process.link/1` (tracked
presences). The subscribe-link path is a no-op in this Phoenix version.

---

## Proposed Fixes

Two approaches are viable. They are not mutually exclusive.

### Fix A: DREAM-side -- guarantee name visibility before init_ack (preferred)

Root cause: DREAM's `gen_server:init_it` bytecode execution may yield at a tick boundary
between `gen:register_name` (the `erlang:register/2` call) and `proc_lib:init_ack`.
Because `erlang:register/2` is a BIF that modifies the global process name table, and
because OTP guarantees the name is visible before `init_ack`, DREAM must enforce the same
ordering.

Concretely: `erlang:register/2` should be synchronous within the current scheduler tick
with respect to any subsequent Erlang-visible operation. If DREAM's BIF currently defers
the name-table insertion to a subsequent tick (via a spawn-intent or async update), that
deferral must be removed or the BIF must return only after the insertion is committed.

This is the correct fix -- it closes a real BEAM-compat gap (OTP guarantees name
registration before `start_link` returns) without touching Phoenix.

Acceptance: after the fix, `g1b_liveview_mounts_over_https` must pass without the 8-second
settle window in `get_with_retry` (cluster.rs lines 134-135) or with a much shorter window
(<=1s), and must pass on the FIRST attempt rather than requiring retries.

### Fix B: Harness-side -- active settle check before first request

A lighter workaround (does not fix the root cause): replace the time-based settle window
in `get_with_retry` with an active `Process.whereis`-style poll against each node via
a control-plane RPC, asserting the shard name resolves before issuing the first HTTP
request.

This requires a control-plane RPC surface on the daemon (currently absent, noted in the
cluster.rs file header). It is more robust than a fixed 8s sleep but does not close the
BEAM-compat gap.

### Fix C: Phoenix-side (decline for this project)

Phoenix could add a wait loop in `Presence.list/1` or `Tracker.list/2` that retries on
`noproc` up to a bounded count. This is reasonable defensive code for a distributed
library. It is not DREAM's change to make; file upstream if the BEAM-compat fix (A)
proves insufficient.

---

## Acceptance Criteria for Closing the Backlog Entry

The backlog entry is closed when ALL of the following hold:

1. `g1b_single_daemon_get_returns_liveview_html` passes (single dist-enabled daemon,
   no retry needed, first GET returns 200 with `id="counter"`).
2. `g1b_liveview_mounts_over_https` passes across all 3 nodes (the retry budget in
   `get_with_retry` may remain as a belt-and-suspenders guard but must not be the
   load-bearing mechanism -- the first attempt must succeed in >= 9 of 10 runs).
3. `DREAMVM_TRACE_EXIT_TO=Elixir.Phoenix.Tracker.Shard` in a 3-daemon run shows zero
   shard exits after the initial boot completes (no crash-and-restart loop).

---

## Source References

- Phoenix.Tracker.Shard source:
  `~/github/phoenixframework/phoenix_pubsub/lib/phoenix/tracker/shard.ex`
  - `start_link/3` (line 96): registers the shard with `name: name`.
  - `init/1` (line 105): `Process.flag(:trap_exit, true)` + subscribe.
  - `list/2` (line 71): `GenServer.call(server_pid, {:list, topic})`.

- Phoenix.Tracker source:
  `~/github/phoenixframework/phoenix_pubsub/lib/phoenix/tracker.ex`
  - `list/2` (line 234): resolves shard name via `Shard.name_for_topic/3`, then calls
    `Shard.list/2` which calls `GenServer.call(shard_name, ...)`.
  - Supervisor spec (lines 351-355): `max_restarts: pool_size * 2, max_seconds: 1`.

- Phoenix.PubSub.PG2:
  `~/github/phoenixframework/phoenix_pubsub/lib/phoenix/pubsub/pg2.ex`
  - `direct_broadcast/5` (line 34): `send({group(adapter_name), node_name}, {:forward_to_local, ...})`.
    This is a raw `send/2` to a registered process name -- it does not raise on noproc
    but does deliver to any registered `PG2Worker` without checking whether the local
    `Tracker.Shard` is up.

- DREAM harness retry loop:
  `crates/dreamvm-acceptance/tests/cluster.rs` lines 82-181.
  The comment at line 88-96 is the first-party record of the observed symptom.

- DREAM ETS match_spec bug (related, now fixed):
  `crates/dreamvm-ets/src/match_spec.rs` line 2527-2530: the `{const, V}` guard arm
  that was crashing Tracker.Shard on every cross-node heartbeat. This was a separate
  issue (ETS badarg, not noproc) fixed before this investigation.

- DREAM process_flag error_handler bug (related, now fixed):
  `crates/dreamvm-bif-erlang/src/process.rs` line 3433: `process_flag(:error_handler)`
  raising badarg was identified as a prior root cause of a "heartbeat storm" in Tracker.Shard.
  Also fixed before this investigation.

- OTP gen_server reference:
  `~/github/erlang/otp/lib/stdlib/src/gen_server.erl` -- `init_it/6`: confirms
  `gen:register_name` is called before `proc_lib:init_ack`.

---

## Disposition

Promote to an active v0.6 chunk. Fix A (DREAM-side name-registration ordering guarantee)
is the correct fix; it closes a real BEAM-compat gap. The backlog entry becomes a
concrete implementation ticket: "ensure `erlang:register/2` is committed to the process
name table before the calling process's next schedulable point, matching OTP's
`gen:register_name` + `proc_lib:init_ack` ordering guarantee."
