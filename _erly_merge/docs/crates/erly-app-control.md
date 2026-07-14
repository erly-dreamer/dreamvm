# erly-app-control

**Status:** anticipated (further out than `erly-file-host` / the
`NodeSubstrate` seam; sequenced in the host tier of the concurrency
buildout, after the supervisor / gen_server host primitives it composes
exist). The mutating-lifecycle sibling of the query-only
`erly-app-runtime` codec. Ships as `erly-app-control-{blocking,tokio}`
per ADR 0031 / 0032; this doc covers the family.

**Layer:** 8 (host tier; depends on `erly-node-substrate` at layer 6 and
the matching Node at layer 7, per ADR 0031 + ADR 0034; composes the
supervisor-host and -- for the `.app` read -- `erly-file-host`).

**Dependencies:** `erly-node-substrate` (**this host is generic over the
`NodeSubstrate` seam, never bound to concrete `erly-node`**; ADR 0034),
`erly-app-resource` (the `.app` resource parser -- the loaded
application's `{application, Name, Props}` spec), `erly-app-runtime` (the
query codec, re-used for the `which/loaded_applications` reads the
controller needs internally), `erly-supervisor-host`
(the application master / top supervisor each started application owns),
`erly-symbols` (`Atom` / `Pid`), `erly-etf` (`Term`). May compose
`erly-file-host` for the `.app` `file:consult`.

**Peer-OTP:** 26.0+ (application-controller protocol stable across the
supported range; `optional_applications` is OTP-24+).

## What this crate is

`erly-app-runtime` is the **query-only** codec for the OTP `application`
module (`which_applications`, `loaded_applications`, `get_all_env`,
`get_key`, ...). Its scope doc explicitly declares the *mutating*
lifecycle out of scope and names the future home:

> **Mutating application lifecycle.** `application:load/1,2`,
> `unload/1`, `start/1,2`, `stop/1`, `ensure_all_started/1,2,3`,
> `ensure_started/1,2`, `takeover/2`, `permit/2`, `set_env/...`,
> `unset_env/...` are out of scope. This is a *runtime-only-query*
> crate; mutating the application lifecycle belongs to a
> `erly-app-control` sibling earned by a consumer profile (deploy
> automation, controlled restarts) that does not yet exist.

That consumer profile now exists: a Rust-side BEAM node  that
must *drive* `application:load` / `start` / `stop` to boot a real OTP
application tree. `erly-app-control` is the **local application
controller** host: it owns the loaded-application table, the started-
application set, the per-application application-master + top
supervisor, the dependency-ordered start sequencing
(`ensure_all_started`), and the start/permanent/transient/temporary
restart-type semantics -- the OTP `application_controller` /
`application_master` logic, hosted on the node substrate.

Per the erly-first policy and the north-star convergence
(`06-concurrency-direction.md` audience #2 + the pure-Rust BEAM VM
vision): the application-controller *logic* is generic OTP semantics, so
it converges into erly over time. the consumer's own Rust application controller
is *temporary-pending-convergence*, not a permanent fork; this crate is
the durable home the logic converges into.

## Scope

### In scope

- **`load(app)` / `unload(app)`** -- read the `.app` resource (via
  `erly-app-resource`, the bytes via `erly-file-host` /
  `file:consult`), validate the spec, register the application in the
  loaded table. The boot-critical first step:
  `application:load` is what reads the `.app` and what
  `ensure_all_started` calls first.
- **`start(app, type)` / `stop(app)`** -- start an application: spawn
  its application master, which starts the application's top supervisor
  via the application callback module's `start/2`, links it, and tracks
  it; `stop` tears that tree down in reverse. Composes
  `erly-supervisor-host` for the supervision tree.
- **`ensure_all_started(app)` / `ensure_started(app)`** -- the
  dependency-ordered start: walk the `applications` /
  `included_applications` / `optional_applications` keys, topologically
  order them, start each not-already-running dependency, roll back on
  failure (the OTP `ensure_all_started` semantics). This is the
  operation a BYO-substrate runtime calls to boot `kernel` / `stdlib` / `sasl` and then
  the user app.
- **`set_env` / `unset_env` / `get_env`-write-path** -- the mutating
  environment surface (the query side stays in `erly-app-runtime`).
- **Application restart types** -- `permanent` / `transient` /
  `temporary` and the node-level consequence when a `permanent`
  application's master exits (the application controller's escalation).
- **The application-controller request protocol** -- register a local
  pid under `application_controller`, route inbound gen_call envelopes
  (a peer or the local VM asking the controller to load/start/stop),
  reply via the substrate's `reply_gen_call`.
- **`AppControlError`** -- typed lifecycle errors (`{error, {already_
  started, App}}`, `{error, {not_started, Dep}}`, `{error, {bad_
  application, _}}`, the `.app`-read failures threaded from
  `erly-app-resource` / `erly-file-host`), never stringified.

### Out of scope

- **The query surface** (`which_applications`, `get_all_env`,
  `get_key`, ...) -- stays in `erly-app-runtime` (out-of-domain here;
  this crate composes it for the reads the controller needs internally,
  it does not re-implement it).
- **The `.app` *parsing*** -- `erly-app-resource` owns the
  `{application, Name, Props}` spec parse (out-of-domain). This crate
  consumes the parsed spec.
- **The `.boot` script executor** -- driving an OTP boot script
  (`init` / kernel bootstrap via a `.boot` interpreter) is a
  *VM-substrate* concern (the consumer owns the executor, consuming
  `erly-boot-script`'s parser). `erly-app-control` is the
  application-controller *logic* the boot script eventually calls into;
  the executor that sequences a `.boot` file is not this crate.
  (Out-of-domain; see the boundary doctrine -- VM substrate is the consumer,
  generic OTP-service logic is erly.)
- **The VM-side BIF wiring** -- registering the `application:` BIFs and
  the `application_controller` / `application_master` processes in
  the consumer's dispatch table is the consumer's thin wrapper, not this crate.
- **Salsa, the analysis tier** (ADR 0003 / out-of-domain).

## Design notes

### Generic over `NodeSubstrate` (ADR 0034) -- non-negotiable

`erly-app-control` **must** be generic over `NodeSubstrate`, never bound
to concrete `erly-node`. The application master is a process it spawns
(`spawn_local`), the top supervisor is an `erly-supervisor-host` it
composes (itself substrate-generic), and the controller registration /
gen_call replies go through the substrate's `register` /
`reply_gen_call`. A BYO-runtime  gets the whole
application-lifecycle logic by implementing `NodeSubstrate` once. This
is the keystone of the north-star convergence: the consumer's temporary Rust
application controller is *replaced* by this crate on the substrate, not
forked from it.

### Composes the supervisor host, not a fork of it

`start/2` boots the application's top supervisor through
`erly-supervisor-host`'s restart machinery rather than re-implementing
supervision. The application master is a thin wrapper that links the top
supervisor and translates its exit into the application-controller's
restart-type policy. Keeping supervision in `erly-supervisor-host` and
lifecycle in `erly-app-control` is the focused-crate split.

### Dependency-ordering is the load-bearing logic

`ensure_all_started` is where the real OTP fidelity lives: the
topological start order over `applications` + `included_applications` +
`optional_applications`, the "already running" short-circuit, and the
roll-back-on-failure. This is pinned against
`lib/kernel/src/application.erl` + `application_controller.erl` at build
time, with a differential oracle (below).

## Performance budget

**Workload.** A handful of `load` / `start` calls per boot;
`ensure_all_started` walks a dependency graph of tens of applications
once at startup. **Budget:** "don't be embarrassing" -- boot-time
sequencing, dominated by the `.app` reads and supervisor starts it
drives, not by the controller plumbing. No benchmark earned at v0.1
(ADR 0015 deferred-with-trigger).

## Trust model

Host tier. The controller acts on `.app` specs the consumer's own
toolchain produced and on lifecycle requests from authenticated peers /
the local VM. Malformed specs surface as typed `AppControlError`, not
panics. No adversarial hardening (trust-model discipline).

## Test strategy

- **Lifecycle unit tests** against the spike's foreign-scheduler
  `NodeSubstrate` stub and `erly-node-blocking`: `load` a fixture
  `.app`, `start`, assert the master + top supervisor exist; `stop`,
  assert teardown; `ensure_all_started` over a small dependency graph,
  assert start order and roll-back-on-failure. Same host loop on both
  substrates (ADR 0034 spike shape).
- **`erly-app-resource` fixtures** drive the `.app`-read path with real
  committed `.app` files.
- **Differential oracle (ADR 0008):** a real OTP node loads/starts the
  same fixture applications; assert our loaded/started-table state and
  `which_applications` reply (via the `erly-app-runtime` codec) match
  OTP's. Deferred-with-engineering-reason until the host-as-service
  harness shape lands; the `erly-app-resource` + state-machine unit
  tests pin the logic in the interim.

## Open questions

1. **Application master granularity** -- whether the application master
   is a distinct hosted process or folded into the controller's state.
   OTP has a separate `application_master`; mirroring that is the
   faithful shape, settled when the start/2 path is built.
2. **`takeover` / `permit` / distributed application** -- the
   distributed-application failover surface (`takeover/2`, `permit/2`,
   the `kernel` `distributed` config) is in-domain long-term but a
   distinct, heavier protocol. Deferred-with-trigger: a consumer doing
   distributed-application failover (the consumer's single-node boot does not
   need it).
3. **Boundary with the `.boot` executor** (see Out of scope) -- the
   exact handoff between a VM's boot-script interpreter and this crate's
   controller surface; coordinated with the the consumer-side boot-executor
   design.
