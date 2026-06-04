# dreamvm-application

Status: **removed from main** (ADR 0012: Rust-AC sunset). Preserved on the
`rust-ac` branch. The `ApplicationController` and related types moved to
`dreamvm-sched/src/application_controller.rs`.
Milestone: v0.5 (B1, B1b); removed ADR 0012 (2026-06-04)
Layer: 7 (was)

## What this crate is

DREAM's `application_controller`: the registered process and boot path that
starts OTP applications. It implements `application:start/1` (and the
`load`/`stop`/`ensure_all_started` surface needed to bring a Phoenix release
up), supervises each started application's top supervisor through an
application master, and owns the application-environment ETS table that
`dreamvm-config`'s `application:get_env/set_env/...` BIFs read and write.

At v0.5 this crate is one of two application-controller paths (ADR 0011). A real
Phoenix app cannot boot without *an* application controller:
`application:start(:phoenix)` and friends are how the supervision tree is
established and how each app's environment (endpoint config, pubsub adapter,
secret key base) becomes visible to the running code.

### Dual-AC disposition (ADR 0011) -- this crate is the Rust-native path

DREAM ships **two** application-controller paths that coexist:

- The **OTP path** (the faithful v0.5 default) runs the *real* OTP
  `application_controller.erl` / `init` in the interpreter, driven by the
  `.boot`-script executor in `dreamvm-code-server::boot.rs` (ADR 0011). It is
  what boots Phoenix exactly as C BEAM does.
- **This crate is the Rust-native path** -- a selectable alternative chosen via
  `dream.toml` `[boot] controller = "rust"` (the default is `"otp"`), and the
  build that the pure-Rust single binary keeps (the OTP-interp boot path is
  Cargo-feature-gated out of that build). Its role is benchmarking the
  interpreted-OTP controller against the native one, and seeding the pure-Rust
  single-binary DREAM.

**Disposition: temporary-pending-convergence, not a permanent fork.** Per the
north star (ADR 0011, `docs/design/02-roadmap.md`, and
`docs/stewardship/erly-boundary.md`), the Rust OTP-service logic
(supervisor / gen_server / `application_controller`) converges into erly over
time, written generic over erly's `NodeSubstrate` seam, with DREAM's
scheduler/process-table as the substrate impl (`dreamvm-node-substrate`). When
that lands, the Rust path consumes erly's hosts and this crate's bespoke
controller converges away. A future implementer should treat this crate as the
*current* home of the Rust controller, not its permanent one -- do not entrench
it (e.g. with a public API a 1.0 sweep would freeze) ahead of the convergence.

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
The interpreter (which depends on this crate) drives the boot redirect and
threads the controller into the per-slot context, keeping the dependency edge
one-way. The B1b application-master protocol (below) runs as **BEAM code**
(`dreamvm_app_master.beam`), not a new Rust runtime dependency: the only
substrate additions are the interpreter's redirect into `boot/4` + the
`register_started/4` intercept, and the scheduler's start-type exit-policy seam
(`master_exited` -> `NodeTerminated`). So the bif-trait/macro,
`erly-app-runtime-tokio`, `erly-boot-script`, and `erly-childspec` deps the
earlier plan anticipated are still not present.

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

## Design as built (B1b): the application-master boot protocol

`start_application/2` does **not** run the callback `Mod:start/2` synchronously.
A real OTP app's `start/2` does `proc_lib:start_link(Sup, ...)` -- it SPAWNS its
top supervisor and BLOCKS on the spawned child's init ack. A blocking receive
reached from inside `apply_fun`'s native re-entry cannot park, so it surfaced as
an interpreter fault (the B1 deferral). Mirroring OTP's `application_master`,
the controller now starts the callback in its **own process**:

- For a callback app, `start_application/2`'s interception REDIRECTS the calling
  process into `dreamvm_app_master:boot(App, Mod, Type, Args)` -- a DREAM-shipped
  BEAM module (`dreamvm_app_master.beam`). `boot/4` `spawn_link`s a master
  process that runs `Mod:start(Type, Args)` directly and blocks awaiting the
  master's ack. Because the master is a real scheduler process, the callback's
  `proc_lib:start_link` + receive (and the supervisor's gen_server init) all
  park and resume normally.
- On `{ok, SupPid}` the master calls `application_controller:register_started(
  App, Type, MasterPid, SupPid)` -- a second intercept that records the started
  app -- then acks the caller (so `start_application/2` returns `ok`) and enters
  its main loop linked to the supervisor. This mirrors `application_master:init/3`
  -> `gen_server:cast({application_started, ...})` (`application_master.erl:143`,
  `application_controller.erl:993`). (`register_started` does **not** link the
  master to the controller -- see the teardown section below for why.)

The start-type exit policy is now **live**, wired scheduler-side. The master is
linked to the controller; when it exits (e.g. the top supervisor crashed and the
master forwards the EXIT), the scheduler's `apply_app_master_exit_policy` calls
`ApplicationController::master_exited`, which finds the started app *by master
pid*, deregisters it, and returns the `StartType::exit_takes_node_down` verdict.
A `permanent` app (or `transient` with a non-`normal` reason) yields
`RunResult::NodeTerminated({application_terminated, App, Reason})`; a real node
maps that to VM shutdown. This mirrors
`application_controller:handle_info({'EXIT', Pid, Reason})`
(`application_controller.erl:1230`).

### Teardown: stop/1 and node-down shut the tree (task #54)

Both teardown paths now actually kill the supervision tree, not just drop the
controller record:

- **`application:stop/1`.** The `stop_application/1` intercept deregisters the
  `running` record (returning the master pid) and then delivers
  `exit(MasterPid, shutdown)` *from the controller*. The master's
  `dreamvm_app_master:main_loop/2` has a `{'EXIT', Controller, Reason}` clause
  that `exit(SupPid, shutdown)`s its top supervisor (cascading to the
  gen_servers / ETS owners / sockets under it) and then exits -- so the whole
  tree dies. Mirrors OTP `stop_application` -> `spawn_stopper` ->
  `application_master:stop/1` -> `terminate/2` (which shuts the child before the
  master exits: `application_controller.erl:856,1451,1470`,
  `application_master.erl:67,227,238`). Pre-fix, stop only removed the record
  and left the master + supervisor + children alive -- a process/resource leak
  per stop/start cycle.

- **Node-down (`NodeTerminated`).** Before surfacing a node-down verdict, the
  scheduler drives a controller teardown pass: `exit(Master, shutdown)` for
  **every remaining running master**, newest-started first (DREAM stores
  `started` in start order and reverses it, matching OTP's newest-first
  `running` list). The `run`/`run_entry` drain loops keep running until the pool
  empties so each app's tree actually tears down (orderly `terminate/1`) before
  the termination is reported. Mirrors OTP `application_controller:terminate/2`
  (`application_controller.erl:1263`), which walks `S#state.running` and
  `exit(Id, shutdown)`s each master.

  **Residual divergence (minor):** the `{application_terminated, App, Reason}`
  term DREAM surfaces carries the master's actual exit reason term (`normal` for
  a permanent app's clean exit, `{bad_return, Other}` for a bad callback return,
  the supervisor's reason for a crash) -- which matches OTP's
  `{stop, {application_terminated, AppName, Reason}}` shape
  (`application_controller.erl:1251`). The shutdown-func / shutdown-timeout
  hooks OTP's `terminate/2` consults (`kernel` env `shutdown_func` /
  `shutdown_timeout`) are not modelled; DREAM exits the masters with a fixed
  `shutdown` and does not monitor-and-wait with a kill-after-timeout fallback
  (the single-scheduler drain loop runs each teardown to completion instead).

> **No master<->controller link (task #54 (3)).** DREAM's
> `apply_app_master_exit_policy` scans the `started` list *by master pid* on
> every process exit, so node-down never depended on a link. Earlier B1b kept a
> decorative master<->controller link "for OTP fidelity"; that was a latent leak:
> the controller is a **taskless, non-runnable placeholder** with no run loop to
> drain a signal queue, so the link enqueued an inert exit signal into it on
> every master death -- under a `max_restarts` storm (temporary apps repeatedly
> start + crash) that queue grows unbounded. The link is now **dropped**:
> `register_started/4` records the start without linking. The by-master-pid scan
> is the actual mechanism. When a future chunk gives the controller a real Task
> (an `application_controller` `gen_server` loop), restore the link and drive the
> policy from its `handle_info({'EXIT', ...})` (the OTP shape,
> `application_controller.erl:1230`) instead of the scan.

Production note: the boot path resolves `dreamvm_app_master` from the loaded
module table, surfacing `undef` (loud) if it is absent. Auto-preloading the
module on a running node rides along with `dreamvm-code-server`'s module-load
path (D1); tests load it explicitly alongside the other behaviour fixtures.

## Definition of done

- [x] `application_controller` registered process tracking loaded/started apps.
- [x] `application:start/1,2` boot path drives the app callback `start/2`.
      **(B1b)** `start_application/2` redirects the caller into the
      `dreamvm_app_master:boot/4` protocol, which spawns the callback as a real
      scheduler process and records `{ok, SupPid}` via `register_started/4`.
      Covered end-to-end two ways: `b1_app_driver`/`b1_simple_app` (a
      non-spawning callback) and `b1b_app_driver`/`b1b_sup_app` (a callback
      whose `start/2` SPAWNS a supervisor that blocks-then-acks -- the
      `b1b_application_boot_spawning_supervisor` test proves the callback's
      blocking receive parks + resumes WITHOUT faulting, booting to
      `{ok, SupPid}` and showing `running`). One remaining gap, with an
      engineering reason (see Deferred): the on-disk `.app`-file path of
      `application:start/1` (`ensure_loaded` -> `code:where_is_file`) is
      `dreamvm-code-server` (D1) territory; the boot uses the in-memory
      `{application, Name, Keys}` resource term, which `application:load/1`
      accepts without disk I/O.
- [x] `application:stop/1` (tears the supervision tree down via
      `exit(Master, shutdown)`, not just deregisters -- task #54),
      `which_applications/0`, `loaded_applications/0`,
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
      encode the OTP policy; unit-tested. **(B1b)** The wiring that *acts* on the
      verdict is now live: `register_started/4` links the master to the
      controller, and `ApplicationController::master_exited` +
      `Scheduler::apply_app_master_exit_policy` halt the node
      (`RunResult::NodeTerminated`) on a `permanent`/`transient` master exit.
      Covered by `permanent_app_master_exit_takes_node_down` and
      `temporary_app_master_exit_does_not_take_node_down` (dreamvm-sched) and the
      `master_exited_*` controller unit tests.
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
- [x] Scope doc flipped to `ready`: the application-master protocol +
      supervisor-tree boot + live start-type exit policy landed in B1b. The only
      remaining out-of-crate dependency is the on-disk `.app` path (D1).

## Open questions (resolved in B1 / B1b)

- *Whether the application master needs a dedicated Rust process or can be
  folded into the controller's link table.* **Resolved: a real process, at
  B1b.** B1 folded the master into the controller's link table for the
  non-spawning case. B1b makes the master a real DREAM process
  (`dreamvm_app_master:master_init/5`) so the spawn-and-synchronise supervisor
  handshake parks/resumes, and so the master<->controller link drives the live
  start-type exit policy. The master is a single process (group-leader / I/O
  forwarding is not built -- the acceptance does not exercise application I/O
  redirection).

## Done (B1b) -- the former B1 follow-up

- **Application-master-as-scheduler-process (supervisor-tree boot + live exit
  policy).** Resolved without the speculative "async-call-from-native"
  primitive the B1 deferral anticipated: rather than blocking native code on a
  BEAM reply, the `start_application/2` interception REDIRECTS the calling
  process into a BEAM protocol (`dreamvm_app_master:boot/4`). The callback runs
  in a spawned master process, so every blocking receive in the chain
  (`proc_lib:start_link`, the supervisor's gen_server init, the master's own
  init_loop) parks and resumes as normal scheduler processes -- no native stack
  is ever blocked. The master records `{ok, SupPid}` via
  `register_started/4` (which also links the master to the controller) and the
  scheduler applies the start-type exit policy on the master's exit
  (`master_exited` -> `RunResult::NodeTerminated`). One small shared-substrate
  addition fell out of this: `erlang:hibernate/0` (gen_server's `loop_hibernate`
  calls it; `gen_server.erl:2338`) is now intercepted as a park-on-receive.
