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
  on supervisor exit, applies the start-type policy (`permanent` -> node down,
  `transient` -> down only on abnormal exit, `temporary` -> log and continue),
  matching `application_master.erl`.
- Owns the application-environment table: a single ETS-backed
  `{{App, Key}, Value}` store. `dreamvm-config` defines the
  `application:get_env/set_env/unset_env/get_all_env/get_key` BIFs over it; this
  crate owns the table's lifecycle (created at controller start, seeded on
  `application:load`, mutated on `set_env`). Path reference:
  OTP reads env via `application_controller:get_env/2-3`
  (`lib/kernel/src/application.erl` get_env clauses) which is an ETS lookup
  against the controller's `ac_tab`; DREAM mirrors that ownership.
- Differential oracle entries for the started/loaded-application views and the
  start-type exit policy (ADR 0008).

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

## Dependencies (v0.5)

- `dreamvm-term` (workspace, layer 4) -- `Term`, `AtomIndex`.
- `dreamvm-error` (workspace, layer 5) -- `Exception`.
- `dreamvm-ets` (workspace, layer 7) -- backing store for the env table.
- `dreamvm-rust-process` / `dreamvm-sched` (workspace, layer 7) -- controller
  and application-master processes.
- `dreamvm-bif-traits` + `dreamvm-bif-macro` -- `#[bif]` dispatch surface.
- `erly-app-runtime-tokio` (workspace) -- application runtime primitives.
- `erly-boot-script` (workspace) -- boot-script representation.
- `erly-childspec` (workspace) -- child-spec / start-type representation.

## Definition of done

- [ ] `application_controller` registered process tracking loaded/started apps.
- [ ] `application:start/1,2` boot path drives the app callback `start/2` and
      establishes the top supervisor under an application master.
- [ ] `application:stop/1`, `ensure_all_started/1,2`, `which_applications/0`,
      `loaded_applications/0`, `load/1,2`, `unload/1`.
- [ ] Application-environment ETS table owned here; shared with `dreamvm-config`
      env BIFs.
- [ ] Start-type exit policy (`permanent`/`transient`/`temporary`) applied via
      the application master.
- [ ] Needs binary matching (chunk A1) to run `proc_lib`-based behaviour
      modules; sequence after A1.
- [ ] Differential oracle entries for started/loaded views + start-type policy.
- [ ] All workspace gates green (fmt, clippy, build, test, check-layers).
- [ ] Scope doc flipped to `Status: ready` with the ADR-0005 release-readiness
      walk clean.

## Open questions

- Whether the application master needs a dedicated Rust process or can be folded
  into the controller's link table. Resolve during B1 against
  `application_master.erl`'s two-process (master + group leader) shape.
