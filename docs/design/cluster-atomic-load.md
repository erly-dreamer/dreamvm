# Cluster-wide atomic code loading: semantics, options, and DREAM's approach

Status: the design and semantics below are current. Both paths it
describes have shipped: the OTP `release_handler` relup path (same-ERTS
upgrades) and DREAM's additive `dreamvm-code-server-cluster` 2PC
coordinator. The version-scope language in this document (references to
"v0.5", "v0.6", and the "v0.6 production-grade gate") is historical
framing from the waves that landed that work; read it as a record of
when the contract was set, not as a pointer to future scope. The
`restart_new_emulator -> {error, no_erts_upgrade_path}` divergence is
unchanged and still the supported behavior.

This document covers what `code:atomic_load/1` actually guarantees, how
per-node atomicity composes (or does not compose) into cluster-wide
atomicity, and how DREAM partitions that work between `release_handler`
and `dreamvm-code-server-cluster`.

Related:
- `docs/crates/dreamvm-code-server.md`, the per-node two-version registry
- `docs/crates/dreamvm-code-server-cluster.md`, the 2PC cluster coordinator
- `docs/decisions/0007-versioning-and-stability.md`, 1.0 contract context
- `docs/decisions/0012-rust-ac-sunset.md`, OTP-AC is canonical; Rust-AC is off main

---

## 1. Single-node atomic semantics

`code:atomic_load/1` is a per-node all-or-nothing swap.

OTP source: `lib/kernel/src/code.erl::atomic_load/1` (OTP 19+).

```erlang
atomic_load(Modules) ->
    case do_prepare_loading(Modules) of
        {ok,Prep} ->
            finish_loading(Prep, false);
        {error,_}=Error ->
            Error;
        badarg ->
            error(function_clause, [Modules])
    end.
```

The semantics are spelled out in the `finish_loading/1` doc in the same
file:

> The loading occurs atomically, meaning that either all modules are
> loaded at the same time, or none of the modules are loaded.

The two steps are `do_prepare_loading` (decodes and validates each module
but does not make them visible) followed by `finish_loading` (calls the
ERTS primitive `erlang:finish_loading/1`, which does the hot swap inside
the emulator lock). In `lib/kernel/src/code_server.erl::do_finish_loading`,
`erlang:finish_loading(MagicBins)` is the single-call boundary:

```erlang
do_finish_loading(Prepared, #state{moddb=Db}) ->
    MagicBins = [B || {_,{B,_}} <- Prepared],
    case erlang:finish_loading(MagicBins) of
        ok ->
            MFs = [{M,F} || {M,{_,F}} <- Prepared],
            true = ets:insert(Db, MFs),
            ok;
        {Reason,Ms} ->
            {error,[{M,Reason} || M <- Ms]}
    end.
```

Either `erlang:finish_loading/1` installs ALL the magic bins and returns
`ok`, or it returns `{Reason, FailedModules}` and NONE are installed.
The ETS update that records the filenames happens only after the ERTS
call succeeds, so a crashed process between the ERTS call and the ETS
write leaves the registry stale but the live code swap already done,
an acceptable transient inconsistency because the module IS loaded and
callable; only `code:is_loaded/1` answers stale until the code server
crashes and restarts.

### What "atomic" means in DREAM's implementation

DREAM's `code:atomic_load/1` wiring (`dispatch_code_bif` in
`dreamvm-interp`) calls `CodeServer::load_module` in a loop over the
batch. The single-loop-body `load_module` is internally atomic per
module (the two-version swap is a single pointer store behind a write
lock), but the batch loop is not held under a single lock across all
modules.

This matches OTP's observable guarantee for single-node in-process
failures: if DREAM crashes mid-loop the node is gone; if it does not
crash, all modules are swapped before any cross-module call can resolve
the new versions, because the interpreter dispatch table is updated
module-by-module and no concurrent process sees a partially-updated
table in OTP's model either (the code index swap is per-module in ERTS
too, not a true multi-module transaction at the ERTS primitive level).

Before committing a batch, DREAM checks every prepared module for an `on_load`
hook and returns `{error, [{Module, on_load_not_allowed}]}` if it finds one.
The staged validation order also matches OTP: duplicate, load, `on_load`, and
`not_purged` failures short-circuit before any generation becomes visible.
`crates/dreamvm-sched/tests/code_loading_pipeline.rs` covers the success path,
rollback-free rejection paths, and error precedence.

---

## 2. Cross-node atomicity options

Per-node atomicity is well-defined. Cross-node atomicity is not a
primitive; it requires explicit coordination. Two paths exist.

### 2a. OTP path: `release_handler` with `sync_nodes` in a relup

The OTP `release_handler` (`lib/sasl/src/release_handler.erl`) drives
relup scripts, the `.script` files that encode an upgrade path between
two release versions. A relup script can include both `sync_nodes` and
`point_of_no_return`.

`sync_nodes` is a barrier: `release_handler` on each node in the
cluster sends `{sync_nodes, Id, node()}` to every other named node and
waits to receive the same message back from each. The source is
`lib/sasl/src/release_handler_1.erl::sync_nodes/2`:

```erlang
sync_nodes(Id, Nodes) ->
    NNodes = lists:delete(node(), Nodes),
    lists:foreach(fun(Node) ->
                      {release_handler, Node} ! {sync_nodes, Id, node()}
                  end, NNodes),
    lists:foreach(fun(Node) ->
                      receive
                          {sync_nodes, Id, Node} -> ok;
                          {nodedown, Node} ->
                              throw({sync_error, {nodedown, Node}})
                      end
                  end, NNodes).
```

A relup that upgrades code across a cluster typically looks like:

```
[
  {load_object_code, {myapp, "2.0", [mod_a, mod_b]}},
  point_of_no_return,
  {sync_nodes, sync1, [node1@host, node2@host, node3@host]},
  {load, {mod_a, brutal_purge, soft_purge}},
  {load, {mod_b, brutal_purge, soft_purge}},
  ...
]
```

`point_of_no_return` (`release_handler_1.erl:338`) updates the code
path and acts as the "commit barrier" for the relup: instructions before
it can be rolled back; instructions after it cannot. The combination of
`point_of_no_return` + `sync_nodes` is the OTP approximation of a
two-phase commit: all nodes clear their local checks before the sync
barrier, then all proceed past it together. Each node calls its own
`code:load_binary` (or `code:atomic_load` when the load instructions
are a batch) after the barrier.

This is 2PC-flavoured but NOT strict 2PC: there is no prepare-vote from
participants back to a coordinator, and a node crash after crossing the
barrier but before completing `load` leaves that node on old code with
no automatic rollback. `release_handler` provides `install_fallback/2`
and rollback support, but it is manual operator-driven, not automatic.

**When to use the OTP path:** standard relup-based rolling upgrades
managed by `mix release` / `rebar3 release` / `systools`. This is what
OTP operators already know and tooling already generates. For v0.6, the
`release_handler` surface is part of the "cluster ops primitives" scope
and DREAM must support it correctly as a BEAM-compat requirement.

### 2b. DREAM path: `dreamvm-code-server-cluster` 2PC fast-path

DREAM's own cluster reload surface is `dreamvm-code-server-cluster`
(layer 9, `docs/crates/dreamvm-code-server-cluster.md`): a strict 2PC
with explicit prepare votes.

```text
  Submit -> Validate -> Distribute -> Stage -> 2PC Commit
         -> per-process code_change -> Purge
```

The coordinator broadcasts `{hot_reload_prepare, UpdateId, Module,
Bytecode, MigrationFn}`. Each participant decodes the bytecode locally
(prepare-side validation), votes `{hot_reload_prepared, UpdateId, FromNode,
ok | {error, Reason}}` back to the coordinator. Only when ALL expected
participants have voted `ok` does the coordinator broadcast
`{hot_reload_commit, UpdateId}`. At that point every participant calls
`CodeServer::load_module` (the per-node two-version swap). Any prepare
error or node loss aborts the whole update.

Key difference from the OTP path: DREAM's 2PC gets prepare-votes before
committing. A node that cannot install (e.g., `old` slot still occupied,
`SlotStatus::Blocked`) votes `{error, not_purged}` at prepare time,
aborting before any node is modified. The OTP relup path discovers the
same condition at commit time on the affected node and leaves other
nodes committed.

The `dreamvm-code-server-cluster` state machine is pure (sans-io): it
returns a `Vec<ClusterReloadAction>` the driver executes. The driver owns
`DreamNode` (transport + nodedown) and `CodeServer` (registry). This
keeps the 2PC logic testable without real sockets.

**When to use the DREAM path:** programmatic hot module swap driven from
application code (e.g. a `code:load_file_cluster/1` BIF or a deployment
controller that wants abort-on-any-failure semantics without writing a
relup). This is the path the v0.5 acceptance test and the D3 canary /
rollback surface use.

### Dividing the work: `release_handler` vs `dreamvm-code-server-cluster`

| Concern | `release_handler` | `dreamvm-code-server-cluster` |
|---|---|---|
| Trigger | `relup` script; operator-driven | Programmatic API; deployment controller |
| Prepare votes | None (sync barrier only) | Explicit per-node votes |
| Partial-cluster commit risk | Yes (post-barrier node crash) | No (any prepare error aborts all) |
| Rollback | Manual via `install_fallback/2` | Automated reverse 2PC (`submit_rollback`) |
| BEAM compat requirement | Yes (v0.6 scope) | DREAM extension (additive) |
| `code_change/3` drive | Per-node, in the relup `apply` instruction | Cluster-wide, in `DriveCodeChange` action |

These two paths are complementary, not competing. `release_handler` is
what OTP tool chains generate and what operators know to reach for.
`dreamvm-code-server-cluster` is the programmatic substrate that DREAM
can expose as a native cluster-reload API with stronger atomicity
guarantees. Both land on the same per-node primitive: `CodeServer::load_module`.

---

## 3. `restart_emulator` and `restart_new_emulator` in relup

OTP relup scripts can include two emulator-restart instructions.

### `restart_emulator`

In OTP, `restart_emulator` is evaluated at the end of the relup script
by `release_handler_1.erl::eval/2`:

```erlang
eval(restart_emulator, _EvalState) ->
    throw(restart_emulator);
```

This causes `install_release` in `release_handler.erl` to call
`init:reboot()`, which sends an `{erlang, halt}` command to the `init`
process. On C BEAM this triggers the `heart` watchdog daemon (started
by `run_erl`) to restart the emulator process using the new release's
startup script.

**In DREAM:** `heart` is in the v0.6 compat-binary scope but DREAM has
no in-process restart loop. When `restart_emulator` fires, DREAM does a
clean shutdown (propagates the halt through the scheduler, closes all
ports, flushes the crash dump). Restart is delegated to the process
supervisor: systemd, Docker, Kubernetes. This is the correct model
for containerised deployments and the only safe one in a Rust binary
without an external watchdog: restarting in-process would leave the heap
in an arbitrary state.

The operator contract: configure your process manager to restart on exit
code 0 (clean shutdown) OR detect the `init:reboot()` via SASL logs and
restart. `run_erl` / `to_erl` pipe management is the `heart` integration
point; DREAM implements the stdio side of that protocol as part of the
v0.6 compat-binary work.

### `restart_new_emulator`

`restart_new_emulator` signals that the upgrade requires a NEW version
of the emulator itself (a new ERTS). OTP handles this by creating a
temporary release that includes the new `erts`, `kernel`, `stdlib`, and
`sasl`, launching the new emulator binary, and continuing the upgrade
in the new process.

**In DREAM:** there is no mechanism to swap the running binary for a
different version of DREAM in place. The entire upgrade-to-a-new-DREAM
path is handled by the process manager (deploy the new binary, restart
the node). When a relup script starts with `restart_new_emulator`,
`install_release` returns `{continue_after_restart, Vsn, Descr}` in OTP
and calls `init:reboot()`.

DREAM's response: return `{error, no_erts_upgrade_path}` from the
`release_handler` surface and log loudly. This is a deliberate fail-loud
policy: silently proceeding with a relup that requires a new emulator on
DREAM would leave the node in an undefined state. The operator must use
their deployment tooling to coordinate an emulator upgrade.

```erlang
%% OTP does this:
{restart_new_emulator, CurrentVsn, Descr} ->
    gen_server:reply(From, {continue_after_restart, CurrentVsn, Descr}),
    init:reboot(),
    {noreply, NS};

%% DREAM does this (fail loud, no silent divergence):
{restart_new_emulator, _CurrentVsn, _Descr} ->
    {error, no_erts_upgrade_path}
```

This is an explicit documented divergence from C BEAM semantics on this
instruction. It is surfaced loudly (not silent), which is consistent with
the resilience doctrine (`docs/stewardship/resilience.md`): a crashing VM
is worse than a typed error; a confusing half-upgrade is worse than a
clear refusal.

---

## 4. ADR context

**ADR 0007** (versioning and 1.0 stability): the `release_handler` surface
is part of the v0.6 production-grade gate. Full OTP parity means operators
who reach for `release_handler` in their relup-managed deployments must get
BEAM-compatible behaviour. The `restart_new_emulator -> {error,
no_erts_upgrade_path}` divergence is documented and explicit; it does not
violate the parity principle because the deviation is loud, not silent.

**ADR 0011 / 0012** (OTP-AC is canonical): the `release_handler` surface
sits above the application controller. ADR 0012 retired the Rust-native
application controller (`dreamvm-application`) and made the OTP-faithful
boot path the only one on `main`. This means `release_handler`'s
`install_release` is always driving the OTP `application_controller` Erlang
process (running in the interpreter); there is no second Rust-AC path to
keep consistent. The dual-path complexity ADR 0012 eliminated would have
been especially sharp for rolling upgrade coordination.

---

## 5. Summary: when does which path apply?

```
Operator-driven relup
  (mix release / rebar3 / systools)
          |
          v
    release_handler::install_release
          |
     runs relup script
          |
    sync_nodes barriers <- OTP's 2PC-flavoured coordination
          |
    code:load (per-node atomic swap)
          |
    restart_emulator -> clean shutdown (DREAM: systemd/Docker restarts)
    restart_new_emulator -> {error, no_erts_upgrade_path} (fail loud)


Programmatic hot reload
  (deployment controller, application code)
          |
          v
    dreamvm-code-server-cluster::submit
          |
    prepare broadcast -> per-node votes
          |
    all ok: commit broadcast -> CodeServer::load_module (per-node atomic)
    any error: abort broadcast -> no nodes modified
          |
    rollback: submit_rollback -> reverse 2PC -> CodeServer::rollback_to_old
```

Both paths land on the same per-node primitive. The OTP path is
BEAM-compat required and operator-familiar. The DREAM 2PC path provides
stronger abort semantics for programmatic callers that cannot tolerate
partial-cluster commits.
