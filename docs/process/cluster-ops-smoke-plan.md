# Cluster ops smoke: research + scenario plan

Research thread #7 from `backlog.md`: "Drive `release_handler` rolling upgrade
across 3 nodes; net partition + heal; node drain; dynamic add/remove."

Trigger stated in backlog: "after `release_handler` scaffolding lands."  That
trigger has NOT fired -- `release_handler` is still ERLY-OWNED and its Chain A
prerequisite (full `file_server_2` + AC proper boot) has not landed.  This doc
plans the work so that execution can begin the moment the trigger is met.

---

## Substrate survey (what DREAM has today)

### The 3-daemon harness (`crates/dreamvm-acceptance/tests/`)

`cluster.rs` drives three real `dreamvm-cli daemon` OS processes against a
private EPMD on an ephemeral port.  The harness generates per-node PKI (CA +
per-node dist certs + HTTPS leaf cert), writes per-node `dream.toml` and
`sys.config` files, and asserts EPMD registration, TLS dist handshake
completion, crash detection (kill -9 drops from EPMD, survivors stay up), and
(in the G1b tier) LiveView mount + cross-node PubSub broadcast + Presence diff
+ rolling hot-reload.  Helpers:

- `start_cluster()` -- dist-only 3-node shape.
- `start_cluster_with_acceptance_app()` -- 3 nodes + Phoenix acceptance app.
- `start_single_daemon_*()` -- bisection shapes.
- `DaemonGuard::kill9()` -- abrupt SIGKILL (the "partition" handle today).
- `DaemonGuard::drop()` -- orderly SIGTERM + EPMD `-kill`.

`harness/probe.rs` has `ping` (plaintext `cluster ping` CLI).

### `erlang:disconnect_node/1`

Wired in `dreamvm-bif-erlang/src/lifecycle.rs`.  The BIF pushes to a
`disconnect_queue` static; the daemon's event loop drains it each iteration and
calls `DreamNode::disconnect`.  Returns `ignored` (not alive), `false`
(self-disconnect or not connected), or `true` (queued).

### `monitor_nodes` / nodedown fanout

`net_kernel:monitor_nodes/{1,2}` is wired.  `DreamNode::nodedown_fanout`
delivers `{nodedown, Node}` and `{nodeup, Node}` signals to subscriber
processes; the `dist_app_failover.rs` test and the `nodedown_fanout.rs` unit
tests cover the delivery path.  Cross-node creation tracking (`peer_creations`
map in `DreamNode`) landed: stale-pid synthesis on peer restart fires when the
reconnecting node reports a different creation counter.

### DREAM 2PC alternative to `release_handler`

`dreamvm-code-server-cluster` (layer 9) provides a strict 2PC cluster reload:
broadcast prepare, collect per-node votes, commit only on unanimous ok, abort +
automated rollback otherwise.  Documented in
`docs/design/cluster-atomic-load.md`.  This is the path available today without
the `release_handler` scaffolding.

The DREAM 2PC does NOT drive `code_change/3` or `relup` scripts; it is a
programmatic code-swap surface.  `release_handler` is the OTP relup-driven
surface.

### `release_handler` status

ERLY-OWNED scaffolding (`erly-release`).  Hard prerequisites:

1. Chain A (full `application_controller` proper boot, `file_server_2`).
2. `application_master:get_child/1` live on DREAM's AC.
3. `erl_prim_loader:read_file/1` on DREAM's code path (used by
   `release_handler_1:load_object_code`).
4. `sys:get_status` reply shape matching OTP's pattern-match target.

None of these have landed as of this writing.  `release_handler` is not
executable in DREAM today; the Rolling Upgrade scenario below documents the
path, not the immediate implementation.

### `global_group` module

Auto-loads and runs through interp; multi-node gaps remain (same status as
`global`; both need Chain A AC).  Not a hard dependency for the partition+heal
or drain scenarios.

---

## Live cluster-ops sweep (2026-06-14)

Before the gated `release_handler` scenarios, a direct sweep drove the
clustered-app + operator operation surface across real 2-node DREAM daemon
clusters (private/embedded EPMD, plaintext + mTLS dist), differential vs an
OTP 29.0.1 `erl -name` cluster where relevant.  Purpose: validate the
just-landed dist reply-routing fix (`gen_server:call`/RPC replies were being
lost on distributed nodes) end to end, and find any remaining gap.

**Verdict: the distributed-operations surface is SOLID after the reply-routing
fix.** Every operation a clustered Erlang/Elixir app + an operator rely on
works against real daemons EXCEPT OTP `global` multi-node convergence.

| Op | Lever | Result |
|----|-------|--------|
| Connectivity (ping / EPMD / handshake / `nodes/0` / monitor_nodes) | `cluster ping`, `cluster.rs`, `tls_mesh`, `partition_heal`, `dynamic_member` | WORKS |
| RPC round-trip + return-value correctness (`rpc:call/4`) | R5b/R6 `cluster app-status`, `cluster status` (differential vs C BEAM oracle) | WORKS -- reply-routing fix confirmed |
| Cross-node spawn / link / monitor / `exit/2` + DOP_EXIT/DOWN + nodedown | `dist_exit_link_e2e`, `dist_spawn_link_monitor`, `multi_peer_remote_monitor` (live 2-daemon differential) | WORKS |
| pg join/leave/get_members convergence | `dynamic_member` | WORKS (pg matches bare `{nodeup, Node}`) |
| Distributed-app placement / failover / takeover | R5b/R6 (differential) | WORKS |
| OTP `global` nodeup acceptance (`global_name_server` up + accepts map nodeup) | live-daemon log | WORKS -- map-nodeup fix validated 2026-06-15 (0 "unexpected" warnings, both nodes) |
| Daemon survival under sustained inbound dist RPC churn (the wedge/SIGSEGV shape) | `global_converge` acceptance test (6 churn rounds, live 2-daemon) | WORKS -- wedge + SIGSEGV fixes hold (0 wedges/segfaults/panics, both alive) |
| **OTP `global` register/whereis/sync cross-node convergence** | `cluster global-converge` + OTP differential | **MOSTLY PROVEN -- nodeup resolver/locker exchange now COMPLETES (init_connect -> ack -> lock_set -> exchange -> resolved on both nodes), `known`/`synced` populate, `register_name` -> `yes`, cross-node `whereis_name` RESOLVES. Sole residual is `registered_names/0`: an `ets:select` reads an empty `global_names` while `lookup`-by-key finds the row -- a `dreamvm-ets` table-visibility defect, NOT the dist path (backlog §7).** |

**The `global` nodeup-shape gap is RESOLVED (2026-06-15).** OTP 29's
`global_name_server` subscribes `monitor_nodes(true, #{connection_id => true})`
and its nodeup `handle_info` clauses require a **map** Info
`#{connection_id := CId}` (`global.erl:1433`).  The map-shaped-nodeup fix makes
the nodeup-drain (`dreamvm-sched/src/run_loop/helpers.rs::apply_nodeup_to_subscribers`
+ `dreamvm-distribution/src/router.rs::deliver_nodeup`) emit
`#{connection_id => CId, node_type => visible}` to MAP subscribers (keyed on
`ProcessFlags.monitor_nodes_with_map_info_count`) and keep the proplist for
legacy LIST subscribers.  Validated live on a real 2-daemon DREAM cluster (OTP
ebins, `start_apps=["kernel","stdlib"]`): `global_name_server` is running on
both nodes and accepts the nodeup -- **0** "received an unexpected message"
warnings (was 2x per node).

**The wedge + SIGSEGV are FIXED and validated (2026-06-15).**  The two
dist+sched defects that previously blocked the convergence proof -- the
kernel-proc wakeup-loss at each inbound nodeup and the raw SIGSEGV under
inbound dist-RPC churn -- are closed ("fix(sched,process): close the dist-load
wakeup wedge + the inbound-churn SIGSEGV").  Validated end-to-end on a live
2-daemon cluster: 6 rounds of `dreamvm-cli cluster global-converge` (each a
fresh hidden-node handshake driving `erlang:whereis` + `global:sync` +
read-only `global` calls -- the exact short-lived-inbound-connection shape that
used to segfault) leave BOTH daemons alive with 0 wedge-sentinel lines, 0
segfaults, 0 panics.  Committed as the survival invariant of the
`global_converge` acceptance test (`crates/dreamvm-acceptance/tests/
global_converge.rs`).

**The nodeup resolver/locker exchange is now FIXED; cross-node `whereis_name`
RESOLVES (backlog §7 Sweep results).**  On a live 2-daemon cluster the full OTP
protocol completes on both nodes (`init_connect -> init_connect_ack -> lock_set
-> exchange -> resolved`), `known`/`synced` populate, `register_name` returns
`yes`, and `whereis_name` on n2 resolves to the n1 pid.  Two
`dreamvm-process`/`dreamvm-sched` defects that previously stalled it at
`init_connect_ack` (the locker never sent `lock_set`) are fixed:
1. **Untabled node atom dropped at the dist flush.**  The locker's
   `gen_server:cast({global_name_server, node(HisTheLocker)}, {lock_set, ...})`
   built its node atom from `erlang:node/1`, which returns a `Term::atom(...)`
   packing an UNTABLED `AtomIndex`; the daemon's outbound dist flush resolves
   the queued `{Name, Node}` target with `AtomTable::by_index` and silently
   dropped the untabled atom -- so `lock_set` never left the node.  Fix:
   re-intern the queued name + node atoms through the shared table at the
   dist-routing chokepoint (`ProcessTable::deliver_send` `{Name, Node}` arm +
   the host-runtime `apply_host_send` `RemoteName` arm).
2. **The locker's `receive ... after` timer was not woken on time.**  The
   daemon's idle park used a flat multi-second backstop that ignored
   `next_timer_deadline`, so the locker's ~200ms `select_node` timeout was not
   re-driven until the backstop fired (exchange crawled at backstop cadence).
   Fix: `Scheduler::schedule_receive_timer_wake` fires the idle-wake `Notify`
   at the receive-timer deadline.  Exchange now completes in ~5ms.

A gated diagnostic was added (`dreamvm_distribution::global_payload`) that
decodes inbound `global_name_server` protocol tags; it localised the stall.

**Sole residual (NON-dist, filed): `global:registered_names/0`.**  The
`register_name` insert into `global_names` lands (an immediate `ets:lookup` by
key finds it) and cross-node `whereis_name` resolves, but a later
`ets:select(global_names, ...)` reads an empty table (`tab2list_len=0`) with no
intervening ETS delete.  `ets:select`/`tab2list` work in isolation on the exact
row shape, so this is a `dreamvm-ets` live table-visibility defect, independent
of the dist convergence path.  Owner: `dreamvm-ets`.  The OTP differential is
captured (OTP 29 2-node `peer`: `whereis_name` on n2 -> the n1 pid,
`registered_names` -> `[myglobal]`, `CONVERGED: true`); DREAM matches all but
`registered_names`.

---

## Scenario 1: Release handler rolling upgrade across 3 nodes

### What it exercises

The OTP relup-driven upgrade path: `release_handler:install_release/1` drives
a `.script` containing `load_object_code`, `point_of_no_return`,
`sync_nodes` barriers, `{load, {Mod, ...}}`, and optionally
`code_change/3` callbacks.  Rolling means node-by-node (n1 -> n2 -> n3),
not all-at-once.

### Substrate gaps (blocking)

- **Chain A / `file_server_2`** -- `release_handler` reads files through
  `erl_prim_loader:read_file/1` and writes via `file:rename/2` /
  `file:make_link/2`.  `file_server_2` must run under the kernel supervisor
  for these to resolve.
- **`application_master:get_child/1`** -- `release_handler_1:get_supervised_procs`
  requires live masters.  Without them, `{suspend,resume,code_change}`
  instructions silently no-op.
- **`sys:get_status` reply shape** -- `release_handler_1:get_proc_state`
  pattern-matches `{status, _, {module, _}, [_, State, _, _, _]}` where
  `State` is `running | suspended`.  DREAM's gen_server reply shape must
  match exactly.
- **`gen_statem:system_code_change/4`** -- gen_statem uses arity 4; DREAM must
  dispatch correctly vs arity 3 for gen_server/gen_event.
- **`RELEASES` file reader/writer** -- landed; end-to-end smoke requires the
  above.

### DREAM 2PC alternative path (available today)

Use `dreamvm-code-server-cluster::submit` to drive a programmatic cluster-wide
module swap:

1. Compile a new version of `ReloadSentinel` (or any sentinel module) with a
   bumped `version/0` return.
2. Submit the new bytecode to the 2PC coordinator.
3. Assert all three nodes reflect the new `version/0` in `code:call` results
   before and after the reload.

This path is NOT `release_handler`; it does not execute a relup script.  It
exercises the 2PC substrate that the rolling upgrade doc describes as the
programmatic alternative.

### Test harness shape (2PC path, available)

```
start_cluster_with_acceptance_app()
  |-- await EPMD formation
  |-- mount LiveView on n1 (baseline session)
  |-- submit 2PC prepare to coordinator
  |-- assert all 3 nodes vote ok
  |-- commit
  |-- assert coordinator reports ok
  |-- assert n1 session still alive (no disconnect)
  |-- call ReloadSentinel.version() on each node via phx_event
  |-- assert version == new value
```

Harness entry: new function in `cluster.rs` calling
`start_cluster_with_acceptance_app()` + a `submit` RPC via the daemon's
distribution channel.

### Test harness shape (`release_handler` path, gated)

```
start_cluster_with_acceptance_app()
  |-- for each node in [n1, n2, n3]:
  |     rpc release_handler:install_release(Vsn) to node
  |     await {nodeup, Node} confirmation from neighbours
  |     assert surviving sessions on other nodes intact
  |-- assert final release version visible on all nodes
```

Executable only after Chain A + erly-release land.

### Pass criteria

- 2PC path: `submit` returns `ok`; all nodes reflect new module version;
  no active LiveView WS disconnects.
- `release_handler` path: `install_release` returns `{ok, _}` on each node;
  no `restart_emulator` exception (DREAM: clean shutdown + systemd restart);
  `restart_new_emulator` returns `{error, no_erts_upgrade_path}`.

---

## Scenario 2: Net partition + heal (2-node split-brain)

### What it exercises

`erlang:disconnect_node/1` + `monitor_nodes` on a live 2-node cluster: force a
partition, assert nodedown delivery, reconnect, assert nodeup delivery.
`global_group` partitioning is a stretch goal (gated on Chain A).

### Substrate gaps

- **`disconnect_node/1`** is wired and drains through the daemon's event loop.
  Gap: the BIF returns `true` (queued), but the daemon's next poll cycle may
  not complete the disconnect within test deadlines on a loaded box.  The
  queue drain interval is ~50ms; tests must wait >=100ms for the disconnect to
  take effect.
- **`monitor_nodes` delivery ordering** -- `nodedown_fanout` delivers to
  all subscribers atomically; the test must wait for the subscriber's mailbox
  message, not just the TCP close.
- **Reconnect / nodeup delivery** -- when the partition heals (the TCP
  connection re-establishes via the `seed_nodes` reconnect loop), `nodeup` is
  delivered to all `monitor_nodes` subscribers.  This path runs through
  `DreamNode::poll_all`'s peer-add branch.  Tested in `tls_mesh.rs` in-process
  but not yet at the 3-daemon level.
- **Cross-node creation tracking across reconnect** -- `peer_creations` map
  handles this.  The in-process unit test in `node.rs` covers the
  same-session-reconnect case.  The cross-node case (remote node restarts
  while peers hold its pids) is documented in backlog.md as a "promote when
  a real consumer hits it" item.

### Test harness shape

Use a 2-node sub-cluster (avoids the Phoenix app complexity for this scenario):

```
start_cluster()  -- 3 nodes with TLS dist
  |-- await n1 + n2 + n3 EPMD registration
  |-- on n1: subscribe to monitor_nodes with map options {connection_id => true}
  |     (delivered via dreamvm-bif-erlang::lifecycle disconnect_queue -> daemon poll)
  |-- call erlang:disconnect_node(n2@...) from n1 via dist RPC
  |-- await {nodedown, n2@...} in n1's subscriber mailbox
  |     -- assert within 2s (50ms poll interval * margin)
  |-- assert n2's dist port is still TCP-connectable (n2 itself is alive)
  |-- assert n3 is still in n1's node list (partition is n1-n2 only)
  |-- wait for n2 to reconnect (seed_nodes loop; <=10s)
  |-- await {nodeup, n2@...} in n1's subscriber mailbox
  |-- assert n2 reappears in n1's nodes() list
```

The harness does not yet have a "run Erlang expression on a daemon node via
RPC."  The required substrate: either expose a control-plane RPC on the daemon
binary (e.g., `dreamvm-cli eval <node> <expr>`) or use the `dist` connection to
call `erlang:disconnect_node/1` via the existing DREAM dist initiator.

Interim approach: replace the RPC call with `DaemonGuard::kill9()` (abrupt
partition -- the crash test shape) and observe nodedown delivery.  This
exercises the nodedown fanout path without needing the `disconnect_node` BIF at
the daemon level.

### Pass criteria

- `{nodedown, Node}` is delivered to `monitor_nodes` subscriber within 2s of
  `disconnect_node` (or kill9) being called.
- `{nodeup, Node}` is delivered to the subscriber when the conn re-establishes
  (within 15s for the `kill9` variant -- reconnect via seed_nodes + new EPMD
  registration + TLS handshake).
- Surviving node's `nodes()` list excludes the partitioned node during the
  partition and includes it again after heal.

---

## Scenario 3: Node drain (graceful pre-shutdown)

### What it exercises

An operator wants to stop a node without dropping sessions: stop accepting new
dist connections, let in-flight requests and supervision trees wind down, then
shut down cleanly.

### Substrate gaps

- **Stop accepting new dist connections.** The daemon binds a TLS dist listener
  via `DreamNode`'s accept loop.  There is no BIF or API today to close the
  listener without terminating the process.  The drain step requires a signal to
  the daemon event loop to stop the acceptor.  Mechanism needed:
  `drain_disconnect_requests` pattern extended to a `drain_listener_close`.
- **Stop accepting new HTTP connections.** Bandit / ThousandIsland's acceptor
  pool is supervised under the Phoenix endpoint.  OTP provides
  `supervisor:terminate_child/2` + `supervisor:delete_child/2` for orderly
  acceptor shutdown.  DREAM's `apply_fun` substrate must run
  `supervisor:terminate_child` without blocking the scheduler.
- **In-flight request drain.** LiveView WS sessions already open must finish or
  be gracefully closed with a `{error, :drain}` reply before the node shuts
  down.  This requires the Phoenix endpoint to honor a drain signal -- no DREAM
  substrate gap, but the test harness needs to assert sessions-in-flight drain
  before the process exits.
- **`-shutdown_time N` enforcement.** Landed: SIGTERM enforces the deadline via
  `begin_shutdown_drain` loop.  The drain scenario uses this as the outer
  deadline.
- **`sd_notify READY=1` / `STOPPING=1`.** `READY=1` is wired.  `STOPPING=1`
  (the systemd pre-stop signal) is not yet emitted.  Drain scenario should emit
  `STOPPING=1` before closing the listener.

### Test harness shape

```
start_cluster_with_acceptance_app()
  |-- await EPMD formation + LiveView mount on each node
  |-- send SIGTERM to n2 (orderly shutdown request)
  |-- assert n2's DaemonGuard::drop sends SIGTERM, waits 800ms
  |-- assert n2 drops from EPMD (DaemonGuard::drop already asserts this via
  |     the crash_kill9 pattern -- re-use)
  |-- assert n1 + n3 receive {nodedown, n2@...} within 3s
  |-- assert n1 + n3 sessions are still alive (they got nodedown but did not crash)
  |-- assert n2's dist port refuses new TCP connections
```

The missing piece: a "drain first, shutdown second" path that closes n2's
listener before SIGTERM.  Today SIGTERM goes directly to process exit.

Interim: test SIGTERM-only shutdown (no drain pre-step) and assert the
nodedown + survivor liveness contract.  Document the dist-listener-close gap
explicitly.

### Pass criteria

- SIGTERM causes the daemon to exit cleanly within `-shutdown_time` deadline.
- `{nodedown, N}` delivered to survivors within 3s.
- Survivor sessions intact.
- (Stretch) dist listener on n2 closes before process exit; new TLS dials are
  refused after drain starts but before SIGTERM.

---

## Scenario 4: Dynamic add/remove (cluster membership churn)

### What it exercises

A new node joins the running cluster at runtime, participates in global state
convergence (pg mesh, ETS replication), then leaves cleanly.  Global state on
surviving nodes must be consistent before and after.

### Substrate gaps

- **Dynamic node join.** The daemon's `[cluster] seed_nodes` list is static
  today: set at startup, not modifiable at runtime.  A new node joining at
  runtime requires it to be listed in the running cluster's seed list OR the
  running cluster to discover it via EPMD.  EPMD-based discovery is not
  implemented (DREAM initiates only to configured seeds).  Gap: dynamic seed
  injection API.
- **pg mesh convergence after join.** When a new node joins, the pg coordinator
  must sync its scope table to the new peer.  This fires through
  `DreamNode::peer_connected` -> `peer_added` -> pg `peer_joined`.  Unit-tested
  in-process; not tested at the daemon level.
- **ETS replication consistency.** DREAM does not replicate ETS tables across
  nodes (Mnesia is out of v0.6 scope).  "Global state convergence" for this
  scenario means pg mesh (presence/pubsub routing) converges, not ETS.
- **Node leave.** Covered by the drain scenario above (SIGTERM or
  `disconnect_node`).  The add/remove scenario adds the join half.

### Test harness shape

```
start_cluster()  -- 3 nodes
  |-- await EPMD formation
  |-- spawn a 4th daemon (n4) that seeds n1 in its dream.toml
  |-- await n4 EPMD registration
  |-- await n4 appears in n1.nodes() list (via EPMD probe + tls_mesh)
  |-- assert pg mesh on n1 now has n4 as a visible peer scope
  |-- SIGTERM n4 (orderly remove)
  |-- await n4 drops from EPMD
  |-- await {nodedown, n4@...} on n1
  |-- assert n1.nodes() no longer contains n4
  |-- assert n1/n2/n3 pg mesh state is consistent (no stale n4 scope entries)
```

The 4th daemon can be spawned by extending `start_cluster_inner` to accept a
`count` parameter, or by adding a new `add_node_to_cluster` helper.

### Pass criteria

- n4 joins within 10s of boot (EPMD registration + TLS handshake + seed dial).
- n4 appears in n1/n2/n3 `nodes()` within the formation window.
- pg scope on n1 includes n4's scope after join.
- After SIGTERM on n4: `{nodedown, n4@...}` delivered to all three survivors;
  pg scope cleaned up; no stale n4 entries in surviving nodes' ETS.

---

## Recommended execution order

All four scenarios are research-gated until at least one prerequisite cluster is
running reliably.  Execution order once the G1b tests are green:

1. **Scenario 2 (partition + heal)** -- builds directly on the existing
   crash test (`crash_kill9_drops_dead_node_survivors_stay_up`).  Uses kill9
   as the partition mechanism; nodedown delivery is already unit-tested.
   Requires only the `monitor_nodes` subscription and nodeup assertion.
   Lowest new substrate cost.

2. **Scenario 3 (node drain)** -- extends Scenario 2 with the SIGTERM-based
   orderly shutdown path.  The SIGTERM path (`DaemonGuard::drop`) already
   exists; the assertion is nodedown delivery + survivor liveness.  The dist-
   listener-close pre-step is a documented gap, not a blocker for the basic
   test.

3. **Scenario 4 (dynamic add/remove)** -- extends the harness with a 4th
   daemon.  The join half is new harness work; the leave half reuses the drain
   shape.  pg convergence is unit-tested in-process; daemon-level test is net-
   new.

4. **Scenario 1 (rolling upgrade) -- 2PC path** -- executable today against the
   `dreamvm-code-server-cluster` API.  Does not exercise `release_handler`.
   Land after the G1b rolling-reload test (`g1b_rolling_reload_keeps_sessions`)
   is green -- that test's session-survival assertion is a subset of this one.

5. **Scenario 1 (rolling upgrade) -- `release_handler` path** -- gated on
   Chain A + erly-release.  Plan the implementation chunk once the trigger
   fires; surface the relup script, `sync_nodes` barrier, and
   `code_change/3` dispatch as the three load-bearing assertions.

---

## References

| Source | Relevance |
|--------|-----------|
| `crates/dreamvm-acceptance/tests/cluster.rs` | 3-daemon harness, G1a/G1b tests, kill9 shape |
| `crates/dreamvm-acceptance/tests/harness/mod.rs` | `start_cluster`, `DaemonGuard`, SIGTERM drop |
| `crates/dreamvm-node/tests/nodedown_fanout.rs` | nodedown fanout unit tests |
| `crates/dreamvm-node/tests/dist_app_failover.rs` | dist_ac + nodedown delivery seam |
| `crates/dreamvm-bif-erlang/src/lifecycle.rs` | `disconnect_node/1`, disconnect_queue |
| `crates/dreamvm-bif-erlang/tests/monitor_node_bif.rs` | `monitor_nodes` BIF unit tests |
| `docs/design/cluster-atomic-load.md` | 2PC vs `release_handler` division of labour |
| `docs/process/backlog.md` | Research thread #7; Hot upgrade lifecycle cluster; Chain A prereqs |
| `docs/process/plan.md` | Current *Now*; G1b pending; Chain A file_server_2 landmine |
