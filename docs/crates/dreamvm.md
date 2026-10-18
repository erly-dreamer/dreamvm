# dreamvm

Persistent scheduler construction propagates host clock qualification through
`VmError::ClockInitialization`, before runtime publication. The environment
builder returns a result rather than assuming host clock support.


Layer: 7

## Purpose

`dreamvm` assembles the low-level bytecode VM. It owns the `Vm` facade used by
one-shot execution, tests, and the persistent scheduler builder consumed by
host-runtime. It also builds the complete static BIF table from the linked BIF
implementation crates.

Rust applications should normally use `dreamvm-native::Vm`. That facade
provides lifecycle, native services, typed messaging, and VM-scoped process
handles. `dreamvm::Vm` is useful when a maintainer or a low-level embedder
needs to load `.beam` data and drive an entry function directly.

## Public surface

`Vm` owns an atom table, lowered module registry, BIF table, code path, logging
backend, and a current-thread Tokio runtime used by its synchronous execution
paths. Each synchronous entry drives that same runtime on a scoped host
thread while its private scheduler runs on the dedicated BEAM stack. Both
threads finish before the call returns, including errors and worker unwind.
Entering the runtime handle alone cannot advance admitted asynchronous work.

- `Vm::new` creates an empty VM with the standard linked BIF inventory.
- `Vm::with_atom_limit` creates the same low-level VM with a checked per-VM
  atom allowance.
- `Vm::load` parses and loads a `.beam` file.
- `Vm::load_bytes` loads a `.beam` image already held in memory.
- `Vm::configure_code_path` supplies directories and embedded archives for
  lazy cross-module loading.
- `Vm::call` accepts heap-independent `OwnedTerm` arguments, activates the
  loaded portable cohort, admits one entry process, and drives its private
  scheduler synchronously.
- `Vm::run_scheduled` is the explicitly scheduled spelling of the same exact
  activated-owner path. It accepts and returns heap-independent `OwnedTerm`
  values.
- `Vm::run_scheduled_etf` accepts a portable ETF argument tree and returns `OwnedTerm` through the same scheduler path.
- `build_bif_table` assembles the BIF resolver used by both execution paths.

The crate re-exports `AtomIndex`, `Class`, `CodePath`, `AtomLimit`, and
`AtomLimitError`. Its execution boundaries expose `OwnedTerm` and `EtfTerm`
for heap-independent values and external-format arguments.
Application protocols should prefer the typed codecs and canonical process
identities exposed by `dreamvm-native`.

## Execution paths

Both call paths use modules lowered through `dreamvm-loader` and `dreamvm-ir`,
then activate the complete portable cohort before entry admission:

```text
Vm::call
    -> private dreamvm-sched
    -> exact activated entry process
    -> result

Vm::run_scheduled
    -> private dreamvm-sched
    -> exact activated entry process
    -> result of the entry process
```

Loaded modules are registered for cross-module dispatch. When a referenced
module is absent, the scheduled path may resolve it through the configured
`CodePath`. Re-loading a module through `load` or `load_bytes` replaces the
entry in this facade's private module map; coordinated hot-code loading belongs
to `dreamvm-code-server`.

The doc-hidden `SchedulerSeed` is internal plumbing between this crate and
`dreamvm-host-runtime`. It is the runtime-free image behind persistent scheduler
assembly: atom admission, loaded modules, code sources, logging state, and
checked process, pending-work, and distributed-cleanup policies, but no Tokio
runtime. The low-level `Vm` composes that seed with the private runtime needed
by its synchronous call paths. The host runtime builds directly from a seed,
so embedded startup does not create and discard a synchronous VM or its
runtime. Schedulers built from one seed share its atom table, its modules, and
its logging state, and clone its code path and optional environment. Each
scheduler consumes the seed's checked policies into its process-layer owners
before it publishes the runtime helper.

The seed retains one original allocation account through every scheduler it
builds. The doc-hidden `Vm::with_atom_limit_and_accounting` and matching seed
constructor accept a composition owner's account before constructing atoms,
logging state, BIF tables, or the private runtime. Default constructors create
fresh uncertified accounts. Neither facade constructor installs an allocator
observer or certifies complete accounting coverage by itself. The ordinary CLI
does both before constructing the facade; generic embedding must supply its
own qualified adapter. Existing imported values retain their
physical allocation origins. Portable module loading enters the original Code
context; construction and the scoped runtime and BEAM worker threads enter
System, with process slices retaining their scheduler-owned category scopes.
Private owned-value wrappers destroy the actual seed inputs and runtime under
these original contexts, including cancellation and unwinding; their scope
does not end before automatic field destruction. Repeated synchronous calls
and persistent scheduler assembly retain the same supplied account without
replacing the independent activated module or term-domain identities.


The nondefault `test-observability` feature is a dev-composition forward to
the scheduler observer. It lets interpreter tests that use this crate as their
dev-only VM facade select one coherent scheduler/interpreter cfg boundary. It
adds no ordinary-build runtime state or public diagnostic surface.

Generated composition may additionally give the seed a bundle-bound
native-text identity input and stateless backend factory. Its profile, archive
identities, and independently observed feature set are already live facts,
while capabilities and ABI facts remain pending. The seed waits for its actual
capability-gated BIF table, finalizes the identity with the canonical helper
and BIF ABI producers, and asks the factory for one move-only construction
pair. Its opaque owner becomes the shared environment's sole native-text
lifetime field. An optional execution consumer borrows that same service
weakly; sibling schedulers do not construct another service. Lifecycle-only
factories produce no execution consumer. Separate seed builds create separate
VM stores even for equal plans. An absent or inexact expectation leaves no
owner and does not change execution. This paired construction does not itself
enable generated entry.

This facade can configure and carry the opaque owner without naming its
backend or exposing a store. The current private service request has no
production caller, so composition grants no generated address, binding,
publication, invocation, or second compilation path beside the legacy hook.
VM shutdown consumes the owner through one synchronized close coordinator and
joins its bounded worker before the term domain begins closing. Concurrent
scheduler shutdown callers wait for that completion rather than treating a
moved-out owner as already closed.

The module store holds portable lowered modules behind `Arc` only as
preactivation input. Each scheduler build activates the complete cohort in its
own VM identity domain. One joined scheduler transaction prepares CodeServer
callable current and the ModuleRegistry successor before either becomes
visible, then commits both with the same exact activated owners. The facade
uses the immutable committed dispatch snapshot to resolve and spawn the entry
process. It never builds a parallel portable dispatch table, and rebuilding
from the same seed creates fresh activated owner identities. Activation and
direct-process admission failures remain typed as `VmError::ModuleActivation`
and `VmError::DirectSpawn`.

`Vm::call` and `Vm::run_scheduled` share this private scheduler path. The
private scheduler owns the sole activation and publication authority for that
invocation, so no second facade registry can coexist with its exact owners.

`Vm::call` and `Vm::run_scheduled` accept public `OwnedTerm` arguments directly
and clone only their immutable owner capabilities into the selected
`EntryPoint`. The scheduler imports the complete batch through the
unpublished child's fresh heap scope. Invalid arguments fail before process
publication. `Vm::run_scheduled_etf` uses the scheduler's portable ETF
compiler to build the same independent owners for callers that already hold
ETF trees. All three paths share name resolution, exact activated-owner
lookup, process admission, and result egress.

These low-level methods do not implicitly boot OTP services. The hidden CLI
entry bridge runs the canonical kernel I/O bootstrap and OTP's
`os:internal_init_cmd_shell/0` on the same private scheduler. The latter
publishes the configured or platform-selected shell through the ordinary
persistent-term authority, as kernel startup does. The bridge then uses
fallible boot-driver admission to install the registered
`user` group leader before publishing its entry. Bootstrap failures remain
facade errors; no separate I/O or process registry is introduced.

## BIF composition

`build_bif_table` begins with lexical inventory registrations. Explicit link
anchors keep each selected BIF family in the executable, while the facade
adds the process BIF resolver. The facade no longer installs the old
`[Term]` callback registries or the owning-term fiber bootstrap row.

The facade admits only active lexical inventories. Its ordinary dependencies
select canonical provider boundaries, including ASN.1, crypto,
file, network, list, map, operating-system monitor, password, SSL, logging,
persistent-term, ETS, and the scheduler stack. Each provider therefore owns
the shape of its reachable selected rows; the facade cannot accidentally unify
a default `[Term]` callback with the selected error and term ABI. Jiffy and
Zstd are included in that selected provider closure. Jiffy retains JSON roots
through its process-owned yielding slab. Zstd uses the same lexical yielding
authority for all OTP leaves, then transfers only owned bytes and typed
resources to the bounded blocking pool for OTP's four dirty CPU operations.
Both providers are unconditional facade dependencies whose selected rows are
retained through their link anchors.

The composition root also owns the production embedded BIF-cost overlay. It is
currently empty: no measured value has passed scheduler-semantics review. The
stateless table retains that immutable value through extension assembly, and
scheduler construction hands the same value to the process and environment
poles. All resolution is finished before dispatch begins.

Not every BEAM function belongs in this table. ETS operations need the owning
process context, code operations need the code server, and host-backed services
such as `pg` use their own dispatch seams. Native application BIFs are linked
at the final application layer and enter through inventory; this layer cannot
depend on an application crate above it.

## Error contract

`VmError` preserves typed causes for loading, IR lowering, interpreter calls,
and atom-table failures. Unknown module and function errors retain the supplied
name and arity. `SchedulerError` is reserved for failures in the low-level
run-to-completion scheduler path that are not BEAM exceptions.
`HaltRequested(i32)` preserves an actual node halt through the scoped execution
thread as a typed result. It does not exit the embedding Rust host, and numeric
process-exit or node-termination reasons are not interpreted as halt statuses.

User-supplied module and function names may fail with an atom-table error when
the VM limit is reached or a name exceeds the BEAM atom length limit. These are
ordinary errors, not panics.

## Runtime boundary

`Vm::call`, `Vm::run_scheduled`, and `Vm::run_scheduled_etf` wait synchronously
for one scoped execution thread with the canonical BEAM interpreter stack.
That thread builds and drives the sole private scheduler, enters the VM's
existing current-thread Tokio runtime, and is joined before returning the
owned result. Thread admission failure is a `SchedulerError`; a panic resumes
on the caller after joining. Leaf async operations retain the same ambient
runtime handle. Attributed blocking BIFs use that runtime's blocking
pool and resume as scheduler traps; they do not occupy the calling scheduler
thread. This facade is not the application embedding lifecycle and does not
start a distributed node.

Application-owned background execution, graceful shutdown, borrowed Tokio
runtimes, multiple VM instances, Rust process homes, and application startup
belong to `dreamvm-host-runtime` and are exposed through `dreamvm-native`.
Node naming, EPMD, distribution listeners, and reconnect policy are composed by
`dreamvm-node` and the CLI daemon.

## Verification

Tests use real `.beam` fixtures for loading and execution, including factorial,
process messaging, OTP behaviors, code loading, and error paths. Focused unit
tests may construct lower-level state when they are checking an invariant that
does not require bytecode.

The memory-query differential executes one pinned-OTP fixture under both C BEAM
and a scheduler whose test executable installs the observing System allocator.
It certifies only that scheduler's completed test adapter, then checks the
ordered categories, same-snapshot relationships, long list traversal, and
error frames. It compares structural results rather than VM-dependent byte
counts. The facade constructors do not certify allocator coverage on their own.

Five integration tests (`phase5_phoenix_boot`, `phase6_3_liveview_mount`,
`phase6_endpoint_bind`, `phase6_endpoint_bind_https`,
`session_cookie_round_trip`) boot the acceptance Phoenix app from
`acceptance/phoenix_app/_build/`, which `just acceptance-fixtures` generates
and Git ignores. They skip with a `SKIP` notice when that tree is absent or
only partially built. `mix` populates it in two stages (dependencies first,
then the app itself), so an interrupted fixture build leaves every dependency
compiled and `dream_acceptance` without an `ebin`. The probes select on the
app's own `dream_acceptance.app`, not on the container directory, because the
container alone cannot tell those two states apart.

Useful commands:

```console
cargo test -p dreamvm
cargo test -p dreamvm --doc
cargo xtask check-layers
just acceptance-fixtures   # generates the Phoenix probes' _build/ tree
just gate
```

See [Architecture](../design/architecture.md) for the surrounding layer map
and [Test discipline](../stewardship/test-discipline.md) for fixture and
differential-test requirements.

## Native artifact boundary

The facade executes loaded BEAM through the sole canonical scheduler. It installs no
legacy generated-code factory or native entry. Sole JIT activation tests and
call-path benchmarks are absent. The existing deep sieve fixture remains an
ordinary scheduled BEAM regression for bounded host stack use and exact output.
Offline native artifact inspection belongs to the Cranelift backend and xtask.

Existing recursive call-out fixtures continue to check exact literal values and
argument preservation under ordinary scheduler allocation pressure. They retain
their short and deep list lengths and validate every constructed element, with
repeated complete passes and scheduled calls sharing the same loaded module.
Generated-code hotness warmup and long cache-collision repetitions are absent
because the current executor does not compile those calls. The reload
scenario uses the selected portable entry and observes the replacement module
on the next external call. These tests install no generated-code hook.

Debugger support defaults to disabled, matching OTP without `+D`.
`configure_debugger(true)` explicitly enables it before calls or scheduler
construction, using the built scheduler's canonical VM registry.
