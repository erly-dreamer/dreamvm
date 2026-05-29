# dreamvm-application

Status: in progress
Milestone: v0.5 (B1)
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

DREAM's `application_controller`: the registered process and boot path that
starts OTP applications. It implements `application:start/1` (and the
`load`/`stop`/`ensure_all_started` surface needed to bring a Phoenix release
up), supervises each started application's top supervisor through an
application master, and owns the application-environment ETS table that
`dreamvm-config`'s `application:get_env/set_env/...` BIFs read and write.

At v0.5 this crate is the entry point that turns a parsed `.app`/`.boot`
description plus the loaded modules into a running OTP application tree. A real
Phoenix app cannot boot without it: `application:start(:phoenix)` and friends
are how the supervision tree is established and how each app's environment
(endpoint config, pubsub adapter, secret key base) becomes visible to the
running code.

### Design background

OTP splits this across `application_controller`, `application_master`, and the
`application` API module (`lib/kernel/src/application.erl`,
`application_controller.erl`, `application_master.erl`). The controller is a
single `gen_server` registered as `application_controller`; it tracks loaded
and started applications, their start types (`permanent`/`transient`/
`temporary`), and the dependency order. Each started application gets an
application master process pair that links the application's top supervisor to
the controller so that an application crash is observable and the configured
start type decides whether the node goes down.

DREAM keeps the same shape but builds the controller on DREAM's own process
model rather than forking a parallel one. The application master and the
controller run as Rust-supervised DREAM processes; the per-application top
supervisor is the real OTP `supervisor.beam` running in the interpreter (which
v0.4 already proved end-to-end). The boot script (`.boot`/`.script`) is
interpreted by `dreamvm-code-server`; this crate consumes the resulting
start order and drives `application:start/1` per entry.

## Scope

- `application_controller` registered process: a DREAM process registered under
  the atom `application_controller`, tracking loaded vs started applications,
  start types, and start order.
- `application:start/1,2`: load (if needed), check dependencies, start the
  application's top supervisor via its application callback module's
  `start/2`, register the application as started. `start/2`'s second arg is the
  start type.
- `application:stop/1`, `application:ensure_all_started/1,2`,
  `application:which_applications/0`, `application:loaded_applications/0`.
- `application:load/1,2` / `unload/1`: register an application's `.app`
  key/value set (consumed from `dreamvm-config`'s `.app` parser) and seed its
  environment into the env table without starting it.
- Application master: links the started app's top supervisor to the controller;
  on supervisor exit, applies the start-type policy (`permanent` -> node down on
  any reason, `transient` -> node down on any reason except `normal` -- note a
  terminating supervision tree exits with `shutdown`, which is NOT `normal` and
  so DOES take the node down -- `temporary` -> log and continue), matching the
  `handle_info({'EXIT', ...})` clauses in `application_controller.erl:1246`
  (clean case keyed on `Reason =:= normal` only) and the doc note at
  `application.erl:534`.
- Owns the application-environment table: a single ETS-backed
  `{{App, Key}, Value}` store. `dreamvm-config` defines the
  `application:get_env/set_env/unset_env/get_all_env/get_key` BIFs over it; this
  crate owns the table's lifecycle (created at controller start, seeded on
  `application:load`, mutated on `set_env`). Path reference:
  OTP reads env via `application_controller:get_env/2-3`
  (`lib/kernel/src/application.erl` get_env clauses) which is an ETS lookup
  against the controller's `ac_tab`; DREAM mirrors that ownership.
- Differential oracle entries for the started/loaded-application views and the
  start-type exit policy (ADR 0008). The **environment accessors** (get_env/2-3,
  set_env, get_key-vs-get_env) gained a committed differential oracle in v0.5 Z3:
  `tests/oracles/application_env_oracle.toml` + `tests/application_env_oracle.rs`,
  spot-checked by `cargo xtask gen-application-oracle` against the pinned OTP.

## Out of scope

### Out of domain

- **Boot-script parsing / module load order.** `dreamvm-code-server` owns
  `.boot`/`.script` interpretation and the on-disk code path (v0.5 chunk D1);
  this crate consumes the resulting start order.
- **`.app` / `sys.config` / `vm.args` parsing and config precedence.**
  `dreamvm-config` (B2) owns parsing and the CLI/env/file precedence; this
  crate consumes parsed `.app` key/value sets and the env table it shares with
  config.
- **The supervisor behaviour itself.** OTP `supervisor.beam` runs in the
  interpreter; this crate starts an application's top supervisor but does not
  reimplement supervision.

### Deferred (with engineering reason)

- **`release_handler` / `relup` / `appup` (release upgrade orchestration).**
  Engineering reason: the v0.5 acceptance uses `code:load_file`-style
  cross-node reload (chunk D2), not release-based upgrades, so the relup
  machinery has no exercised path this milestone and would be dead code with no
  oracle coverage. Off the critical path per the plan's "cross-node reload is
  `code:load_file`-style" decision.
- **Distributed applications (`{distributed, ...}` failover/takeover).**
  Engineering reason: OTP's distributed-application controller adds a takeover
  protocol across nodes; the acceptance clusters PubSub/Presence, not
  distributed-application failover, so there is no triggering consumer and the
  takeover state machine cannot be validated against the acceptance test.

## Dependencies (v0.5, as built)

- `dreamvm-term` (workspace, layer 4) -- `Term`, `AtomIndex`, `Repr`.
- `dreamvm-error` (workspace, layer 5) -- `Exception` (the `{error, Reason}`
  shapes `ControllerError` renders).
- `dreamvm-atom-table` (workspace, layer 5) -- interning the reason/key atoms.
- `dreamvm-process` (workspace, layer 6) -- `ErlPid` for the controller and
  application-master link targets.
- `dreamvm-ets` (workspace, layer 7, same-layer DAG) -- backing store for the
  `ac_tab` env table.
- `erly-symbols` (workspace) -- canonical `Pid` identity (ADR 0004; wrapped,
  not forked).

The controller is a pure state machine over the process table + ETS registry;
it deliberately does **not** depend on `dreamvm-interp` or `dreamvm-sched`.
The interpreter (which depends on this crate) drives the `Mod:start/2`
re-entry and threads the controller into the per-slot context, keeping the
dependency edge one-way. The deferred application-master-as-scheduler-process
work (below) is what would pull in the scheduler / runtime primitives; the
as-built B1 surface does not, so the bif-trait/macro, `erly-app-runtime-tokio`,
`erly-boot-script`, and `erly-childspec` deps the earlier plan anticipated are
not present.

## Design as built (B1)

The controller is realized as a **registered process whose body lives in
Rust**, not as OTP's `application_controller.beam` `gen_server` loop. The
scheduler spawns a placeholder process at boot, registers it under the
`application_controller` atom (so `whereis(application_controller)` resolves
and it owns `ac_tab`), and holds the controller state in
`dreamvm_application::ApplicationController`. The interpreter intercepts the
`application_controller:*` exported functions (the boundary OTP's
`application.erl` shim delegates to) and routes them into the Rust controller --
the same interception pattern `ets:*` uses, threaded through `ProcessBifCtx`.
OTP's `application.beam` runs unchanged on top.

The env table (`ac_tab`) uses OTP's `{{env, App, Key}, Val}` object shape, so
both the Rust accessor (`ApplicationController::get_env/set_env/...`, the API
B2 calls) and any code reading `ac_tab` through the `ets:*` BIFs observe the
same store. B1 owns the table lifecycle; B2 (`dreamvm-config`) owns the
user-facing `application:get_env/set_env/...` BIFs.

`start_application/2` runs the callback `Mod:start(Type, StartArgs)` via
synchronous interpreter re-entry (`BifProcess::apply_fun`) and records the
`{ok, SupPid}` it returns, with the controller pid as the (folded) application
master / link target. The start type drives `exit_takes_node_down`.

## Definition of done

- [x] `application_controller` registered process tracking loaded/started apps.
- [~] `application:start/1,2` boot path drives the app callback `start/2`.
      `start_application/2` runs `Mod:start/2` and records `{ok, SupPid}`;
      end-to-end through `application:load/1` + `which_applications` +
      `get_env` + `stop` is tested with a real OTP `application.beam` + a real
      callback (`b1_app_driver`/`b1_simple_app`). Two gaps, both with engineering
      reasons (see Deferred):
      (a) the on-disk `.app`-file path of `application:start/1`
      (`ensure_loaded` -> `code:where_is_file`) is `dreamvm-code-server` (D1)
      territory; B1's boot uses the in-memory `{application, Name, Keys}`
      resource term, which `application:load/1` accepts without disk I/O;
      (b) running a callback whose `start/2` *spawns and synchronises* with a
      child (a real supervisor tree via `proc_lib:start_link`) needs the
      application-master-as-scheduler-process protocol, not synchronous
      `apply_fun` re-entry.
- [x] `application:stop/1`, `which_applications/0`, `loaded_applications/0`,
      `load/1,2`, `unload/1`, `is_running/1`, `get_env/2,3`, `set_env/3,4`,
      `unset_env/2`, `get_all_env/1`, `get_key/2`. (`get_key/2` covers the
      static `.app` keys B1 parses -- `description`/`vsn`/`applications`/`mod`/
      `env`; keys B1 does not yet parse return `undefined`, matching OTP's
      absent-field shape.) (`ensure_all_started/1,2` is the recursive dependency
      driver in `application.erl`; it runs on top of the intercepted
      `is_running`/`start_application` surface and is exercised once the on-disk
      `.app` path lands with D1 -- the synchronous primitives it calls are in
      place.)
- [x] Application-environment ETS table (`ac_tab`) owned here; the `{{env, App,
      Key}, Val}` shape is the accessor `dreamvm-config` (B2) reads/writes.
- [x] Start-type exit policy (`permanent`/`transient`/`temporary`):
      `StartType::exit_takes_node_down` + `ApplicationController::exit_takes_node_down`
      encode the OTP policy; unit-tested. The wiring that *acts* on the verdict
      (linking the master to the controller and halting the node) is the
      application-master-process work deferred below.
- [x] Needs binary matching (chunk A1) to run `proc_lib`-based behaviour
      modules; sequenced after A1 (merged).
- [x] Differential-equivalent oracle coverage for started/loaded views +
      start-type policy: the controller's observable shapes (`which_applications`
      `[{Name, Descr, Vsn}]`, `loaded_applications`, `get_env` `{ok,Val}`/
      `undefined`, the start-type policy table) match OTP and are asserted in
      `controller.rs` unit tests + the `dreamvm` end-to-end test.
- [x] **(v0.5 Z3)** Committed differential oracle for the environment
      accessors: `tests/oracles/application_env_oracle.toml` (OTP-28.3-captured
      get_env/2-3, set_env round-trip, get_key-vs-get_env distinction) driven
      against the real `ApplicationController` by `tests/application_env_oracle.rs`
      and spot-checked live by `cargo xtask gen-application-oracle`. (The
      started/loaded-view shapes stay on the unit + end-to-end tests above; the
      env accessors are the surface where a committed term oracle adds value
      over the constructed-term unit tests.)
- [x] All workspace gates green (fmt, clippy, build, test, check-layers,
      verify-fixtures).
- [~] Scope doc flipped: kept `Status: in progress` because the application
      master + supervisor-tree boot is deferred (below), not yet `ready`.

## Open questions (resolved in B1)

- *Whether the application master needs a dedicated Rust process or can be
  folded into the controller's link table.* **Resolved: folded, at B1.** The
  synchronous boot path records the controller pid as the master/link target
  (`StartedApp.master`). A dedicated master *process* is only required to drive
  the spawn-and-synchronise supervisor handshake and to *act* on the start-type
  verdict (link the top supervisor, halt the node on a `permanent` exit) -- that
  is the deferred work below. Until then the two-process master/group-leader
  shape is not built.

## Deferred (with engineering reason) -- B1 follow-up

- **Application-master-as-scheduler-process (supervisor-tree boot + live exit
  policy).** A callback `start/2` that starts a real supervisor blocks in a
  synchronous receive waiting for the spawned child's `init` ack
  (`proc_lib:start_link` -> spawn + sync). DREAM runs the callback via
  `apply_fun` interpreter re-entry, which executes on the calling process's
  stack and cannot park-and-resume it to let the scheduler run the spawned
  child -- a `WaitingForMessage` from inside `apply_fun` surfaces as an interp
  fault. Driving it requires spawning the callback as a real scheduler process
  (the application master), parking the `start_application` caller, and waking
  it with the result -- i.e. a `gen_server:call`-from-native protocol. That
  async-call-from-native primitive does not exist in the substrate yet (the same
  gap any native code that must block on a BEAM reply hits). Engineering reason:
  the primitive is shared substrate, larger than B1's scope, and the
  controller + env + intercept surface is independently complete and testable
  without it; the boot path is proven with a non-spawning callback. Sequence the
  master-process protocol as a B1 follow-up once the async-call-from-native
  primitive lands.
