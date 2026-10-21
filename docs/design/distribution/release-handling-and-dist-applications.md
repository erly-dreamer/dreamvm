# Release handling and distributed applications

Status: Current.

DREAM supports same-ERTS OTP release upgrades and the basic distributed
application lifecycle. Release orchestration stays in OTP's BEAM modules;
DREAM supplies the code-generation, process, file, and restart primitives those
modules call. Distributed applications currently use a smaller OTP-compatible
controller rather than the full `dist_ac` implementation.

This page describes the current maintainer contract. It does not cover DREAM's
separate strict cluster-reload protocol; see
[cluster-wide atomic loading](cluster-atomic-load.md) for that distinction.

Related documents:

- [code-server scope](../../crates/dreamvm-code-server.md) for module generations,
  staging, and embedded release artifacts;
- [node-substrate scope](../../crates/dreamvm-node-substrate.md) for the host-to-VM
  message boundary used by node events and application-controller replies;
- [OTP application-controller decision](../../decisions/0012-rust-ac-sunset.md);
- [cluster operations smoke plan](../../process/cluster-ops-smoke-plan.md) for the
  remaining live-cluster scenarios.

OTP behavior cited here is checked against the version pinned in `mise.toml`.
The local OTP source of record is `~/github/erlang/otp/`, especially
`lib/sasl/src/release_handler*.erl`, `lib/sasl/src/systools*.erl`, and
`lib/kernel/src/dist_ac.erl`.

## Release model

OTP releases use a set of related artifacts:

| Artifact | Role |
| --- | --- |
| `.app` | Application metadata, dependencies, callback module, and version. |
| `.rel` | Release name, ERTS version, and application versions/start types. |
| `.script` / `.boot` | Text and ETF forms of the boot instruction stream. |
| `.appup` | Per-application upgrade and downgrade instructions. |
| `relup` | Resolved release-wide instruction streams generated from `.appup` files. |
| `sys.config` / `vm.args` | Runtime application environment and emulator arguments. |
| `RELEASES` | Installed-release registry under `$ROOT/releases/`. |

Build-time generation is OTP behavior. DREAM runs the real `systools` modules
to generate boot scripts and relups; byte differentials compare their output
with the pinned C BEAM. Rust-side assembly and inspection use `erly-release`
and the sibling erly parsers for `.rel`, boot scripts, relups, application
resources, tarball contents, and the `RELEASES` registry.

At runtime, DREAM auto-loads the real `release_handler.beam` and
`release_handler_1.beam`. The modules are not rewritten in Rust. Their
low-level relup instructions reach these existing VM services:

| Relup operation | Runtime service |
| --- | --- |
| `load_object_code` | `erl_prim_loader:read_file/1` and the VM code path. |
| `load`, `remove`, `purge` | `code:*` and `erlang:finish_loading/1`. |
| `suspend`, `resume`, `code_change` | OTP's `sys.beam` over live supervised processes. |
| `stop`, `start` | OTP supervisor operations. |
| `sync_nodes` | Registered process messages, receives, and node-down detection. |
| `apply` | Ordinary BEAM apply. |
| restart instructions | DREAM's restart contract described below. |

`release_handler_1` divides a relup at `point_of_no_return`. Work before that
point may still be rejected without installing the new code path. Work after it
is not transactional: a failure can leave a partially upgraded node. This is
OTP behavior, and DREAM must not claim stronger rollback guarantees for the
standard relup path.

### Installing a same-ERTS release

`release_handler:check_install_release/1,2` validates the selected script and
may check purge eligibility without applying the upgrade.
`release_handler:install_release/1,2` then evaluates the script using OTP's
`release_handler_1`. The verified same-ERTS path can:

- read replacement BEAM files through `erl_prim_loader`;
- suspend a live supervision tree;
- install a new module generation;
- call the appropriate `code_change` callback for `gen_server`, `gen_statem`,
  and supervisors;
- resume the migrated processes; and
- return the same result and observable process state as C BEAM for the tested
  relup.

Process discovery matters here. OTP's `release_handler_1:get_supervised_procs/0`
walks `application_controller`, application masters, and supervisors. DREAM
boots the real OTP application controller and application masters, so this walk
returns live children rather than silently turning `suspend` and `code_change`
into no-ops.

The `sys` reply shape is also part of the contract. In particular,
`release_handler_1` expects `sys:get_status/1` to contain a five-element status
list whose state is `running` or `suspended`. OTP's real `sys.beam` and
behavior modules run unchanged; DREAM's process and message substrate must keep
that round trip exact.

### The `RELEASES` registry

`RELEASES` stores `{release, Name, Vsn, ErtsVsn, Libs, Status}` records. The
relevant statuses are `unpacked`, `current`, `permanent`, and `old`.

The lifecycle follows OTP's state machine:

- registering a release adds it as `unpacked`;
- a successful install marks it `current` in the handler's memory;
- `make_permanent/1` writes the selected release as `permanent` and demotes the
  previous permanent release to `old`;
- rebooting an old release makes that release permanent again.

`install_release` and `check_install_release` do not themselves persist the
in-memory `current` status. When OTP writes the registry, a `current` entry is
serialized as `unpacked`, so a restart never treats an uncommitted install as
permanent. The master-node write form stages `RELEASES.change` and renames it
over `RELEASES`; the local host primitive preserves the original file if the
commit fails.

`erly-release` provides typed registry parsing and term-equivalent writers for
Rust consumers. Runtime writes made by OTP's `release_handler` use OTP's own
term formatter, which is why the byte-level lifecycle oracle remains meaningful.

### Restart behavior

DREAM cannot replace its emulator inside a running Rust process.

- A same-ERTS relup containing `restart_emulator` performs an orderly DREAM
  shutdown. An external supervisor such as systemd, a container runtime, or an
  orchestrator must start the binary again with the intended release.
- A target release whose `erts_vsn` differs from the running DREAM ERTS version
  is rejected before installation with `{error, no_erts_upgrade_path}`. This
  prevents OTP's `restart_new_emulator` continuation from promising a new ERTS
  binary that DREAM cannot launch. The registry read runs on the scheduler's
  blocking code-service worker; the calling process traps while the check is in
  flight.
- DREAM does not run OTP's external `heart` program. The small `heart` command
  surface used by `release_handler` is therefore a no-op, allowing the supported
  clean-shutdown path to reach `init:reboot/0` without an unrelated `badarg`.

This is an intentional compatibility boundary, not an in-process ERTS-upgrade
mechanism.

## Code generations and purge semantics

Each module has at most two callable generations: current and old. Loading a
replacement moves the prior current generation to old. A further replacement
is rejected with `not_purged` until the old generation is removed; DREAM does
not silently discard executable code.

The purge operations inspect live process frames:

- `code:soft_purge/1` leaves the old generation in place and returns false when
  a process still refers to it;
- `code:purge/1` terminates processes that retain old-code frames before
  dropping the old generation;
- `erlang:check_old_code/1` reports whether an old generation exists; and
- `erlang:check_process_code/2,3` reports whether a particular live process
  refers to that old generation.

The process scan includes the current instruction pointer, return frames,
exception and continuation state, and other stored instruction references
owned by the interpreter. Code loading, purge orchestration, and process
lifecycle remain separate owners: the code server stores generations, while
the scheduler performs authoritative live-frame scans and process termination.

`code:atomic_load/1` is atomic within one VM. All candidates are prepared and
validated before `erlang:finish_loading/1` publishes the batch. Failure leaves
the prior generations visible. This guarantee does not extend across nodes;
standard OTP relups coordinate per-node installs with barriers rather than a
strict distributed transaction.

## Distributed applications

A distributed application is configured in the kernel environment. For
example:

```erlang
{distributed, [
  {my_app, 5000, ['primary@example', 'standby@example']}
]}
```

The node list is the placement and failover order. The optional timeout delays
failover; `infinity` disables the timer. Tuple groups accepted by OTP are
flattened in source order by DREAM's current controller.

### Startup and placement

DREAM currently runs `dreamvm_dist_ac.beam`, registered as `dist_ac`, rather
than OTP's full `dist_ac.beam`. It participates in the real
`application_controller` protocol: it takes control of configured distributed
applications and answers the controller's load, start, stop, failover, and
takeover messages.

The daemon owns the startup barrier. It starts the kernel, binds the
distribution listener, waits for mandatory peers, and only then starts
configured distributed applications. While waiting it also accepts inbound
distribution handshakes, so two peers that name each other as mandatory do not
deadlock by dialing simultaneously. Optional peers are best-effort; missing
mandatory peers fail boot after `sync_nodes_timeout`.

There is one startup barrier. The daemon reads the `sync_nodes_*` configuration
from the release layout and does not seed those keys into the interpreted
application controller, which would make OTP's `kernel_config` run a second
barrier. Before application placement, the daemon publishes the connected-peer
snapshot to the VM so `nodes()` reflects the membership used for election.

The controller chooses the first configured node that is local or connected.
That node starts the application; other nodes keep it loaded but not running.
This placement is covered against a two-node C BEAM oracle.

### Failover and takeover

The compatibility controller tracks node-up and node-down events through
`net_kernel:monitor_nodes/1`:

- when the active node goes down, surviving standbys wait for the configured
  timeout and repeat the ordered election;
- only the elected survivor asks the application controller to start the app;
- when a higher-priority node returns, the temporary holder stops its local
  copy and hands placement back to the returning node.

OTP allows a brief interval in which both instances run during takeover. DREAM
does not promise a zero-overlap handoff. The tested two-node lifecycle matches
the pinned C BEAM placement sequence: primary, failover to standby, then
takeover back to the primary.

### Current distributed-application limits

`dreamvm_dist_ac` now runs the parts of OTP's protocol that decide *where* an
application may run:

- `sync_dacs` at start-up inside the cluster-wide
  `global:trans({dist_ac, sync_dacs}, Fun)`, with the `dist_ac_new_node`
  introduction exchange, so a node joining a running cluster learns what is
  already started instead of electing positionally in ignorance;
- the local, non-blocking `global:set_lock({dist_ac, self()}, [node()], 0)`
  guard with a 100 ms re-send on the placement request, which is the OTP
  ordering that keeps placement from deadlocking against an in-flight takeover;
- `{dist_ac_app_started, Node, Name, Res}` broadcast on every locally committed
  start, so the previous holder stops its copy on a positive handoff rather
  than by guessing; and
- the `{get_nodes, _}` and `{takeover_application, _, _}` calls that OTP's own
  `dist_ac:takeover_application/2` makes, so `application:takeover/2` works and
  is serialized by OTP's code rather than a re-implementation of it.

The transaction runs only once distribution is up. This controller is started
as a pre-barrier boot instruction, when `node()` is still `nonode@nohost`, and
`global:trans/2` captures its node set once — so a transaction begun there
would lock, and later try to unlock, a node that no longer exists. OTP gates
the same work behind `kernel_config`'s `{go, _}` message for the same reason
(`dist_ac.erl:271-277`); DREAM has no `kernel_config`, so the controller waits
for its own node name instead.

Still omitted:

- weight tie-break (`dist_ac_weight` / `find_any_node`), reachable only through
  `{N1, N2}` equal-preference groups in the `distributed` config; a plain
  ordered list elects positionally at every node, as OTP's `find_start_node/5`
  also does;
- the permission model (`permit_application`,
  `permit_only_loaded_application`); and
- partition-heal reconciliation, where DREAM's `{nodeup, _}` hand-back is
  deliberately *more* eager than OTP, which has no `nodeup` clause at all. This
  is a known divergence, tracked in the backlog, not a closed gap.

Evidence now covers three nodes and contention: `r7_dist_app_takeover_contention`
drives placement, failover with a genuine standby that must not win, rejoin, and
two concurrent `application:takeover/2` calls, asserting the result against a
committed C BEAM oracle. `global_trans_lock_diff` proves the lock underneath in
both directions against a live C BEAM node in the same cluster. That supports
the ordered placement, failover, and contended-takeover cases; it still does not
justify a general claim of full `dist_ac` compatibility.

The controller uses existing node-substrate mechanisms: node-up/down events,
registered-name sends to the application controller, mailbox receive, and local
node identity. Distributed application policy does not belong in the
`NodeSubstrate` trait, and the current controller requires no release-specific
trait operation.

## Ownership boundaries

| Owner | Responsibilities |
| --- | --- |
| OTP BEAM modules | `systools` generation, relup evaluation, application lifecycle, supervision, and `sys` callbacks. |
| `erly-release` and sibling erly crates | Portable parsing and writing of release, boot, relup, application, tar, and registry artifacts. |
| `dreamvm-code-server` | Current/old generations, staged loads, code paths, embedded artifacts, and per-VM atomic publication. |
| `dreamvm-sched` / `dreamvm-interp` | Live-frame scans, purge effects, BEAM execution, system-message fidelity, and the different-ERTS install guard. |
| `dreamvm-config` | Runtime configuration projections and the release-registry view used by the install guard. |
| `dreamvm-cli` daemon | Distribution listener startup, the `sync_nodes` barrier, and deferred distributed-application start. |
| `dreamvm_dist_ac.beam` | Current ordered placement, failover, and takeover policy. |
| `dreamvm-node-substrate` / `dreamvm-node` | Host message transport, node events, membership, and distribution I/O; not release policy. |

`dreamvm-code-server-cluster` is an additive DREAM API with a prepare/vote/commit
protocol. It does not execute relup scripts and is not a replacement for
`release_handler`.

## Verification

The maintained evidence is organized by contract rather than implementation
milestone:

- [systools boot-script differential](../../../crates/dreamvm/tests/systools_make_script_probe.rs)
  and [relup differential](../../../crates/dreamvm/tests/systools_make_relup_probe.rs);
- [supervised-process discovery](../../../crates/dreamvm/tests/get_supervised_procs_probe.rs),
  [system-message behavior](../../../crates/dreamvm/tests/r2_sys_chain_probe.rs),
  and [live-frame purge](../../../crates/dreamvm-sched/tests/purge_live_frame_oracle.rs);
- [same-ERTS install differential](../../../crates/dreamvm/tests/r3_install_release_probe.rs),
  [registry lifecycle differential](../../../crates/dreamvm/tests/r4_releases_lifecycle_probe.rs),
  [release queries](../../../crates/dreamvm/tests/release_handler_query_probe.rs),
  and [restart boundaries](../../../crates/dreamvm/tests/release_restart_intercept_probe.rs);
- [in-VM placement](../../../crates/dreamvm/tests/r5_dist_app_placement_probe.rs),
  [two-daemon placement](../../../crates/dreamvm-acceptance/tests/r5b_dist_app_placement.rs),
  [failover and takeover](../../../crates/dreamvm-acceptance/tests/r6_dist_app_failover.rs),
  and [substrate conformance](../../../crates/dreamvm-node-substrate/tests/conformance.rs).

The release differentials require the `mise.toml`-pinned OTP installation. The
daemon tests also require the built `dreamvm-cli` binary. The focused suites
can be run with:

```bash
cargo nextest run -p dreamvm \
  --test r2_sys_chain_probe \
  --test r3_install_release_probe \
  --test r4_releases_lifecycle_probe \
  --test release_handler_query_probe \
  --test release_restart_intercept_probe \
  --test systools_make_script_probe \
  --test systools_make_relup_probe
cargo nextest run -p dreamvm-acceptance \
  --test r5b_dist_app_placement \
  --test r6_dist_app_failover
cargo nextest run -p dreamvm-node-substrate \
  -E 'test(dist_ac_failover_takeover_rides_existing_seam_ops)'
```

Finish repository changes with `just gate`; use `just preflight` when changing
runtime behavior or release fixtures.

## Current follow-ups

- Exercise a three-daemon same-ERTS relup with a real relup `sync_nodes`
  barrier, a live `code_change`, and the OTP partial-commit failure mode.
- Cover the happy paths for release-tar unpacking, removal, and fallback through
  the live OTP `release_handler`, not only registry parsing, transition bytes,
  and error results.
- Complete full `dist_ac` coordination before claiming general multi-node
  distributed-application compatibility: DAC synchronization, global locks,
  permissions/weights, and concurrent multi-app partition/heal cases.
- Keep the separate strict cluster-reload transport work in
  `dreamvm-code-server-cluster`; do not fold its stronger transaction semantics
  into the OTP relup contract.
