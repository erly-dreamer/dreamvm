# dreamvm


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
paths.

- `Vm::new` creates an empty VM with the standard linked BIF inventory.
- `Vm::with_atom_limit` creates the same low-level VM with a checked per-VM
  atom allowance.
- `Vm::load` parses and loads a `.beam` file.
- `Vm::load_bytes` loads a `.beam` image already held in memory.
- `Vm::configure_code_path` supplies directories and embedded archives for
  lazy cross-module loading.
- `Vm::call` activates the loaded portable cohort, admits one entry process,
  and drives its private scheduler synchronously.
- `Vm::run_scheduled` is the explicitly scheduled spelling of the same exact
  activated-owner path. In the selected build it accepts and returns
  heap-independent `OwnedTerm` values.
- `Vm::run_scheduled_etf` accepts a portable ETF argument tree in the selected
  build and returns `OwnedTerm` through the same scheduler path.
- `build_bif_table` assembles the BIF resolver used by both execution paths.

The crate re-exports `Term`, `AtomIndex`, `ReprView`, `Class`, `Exception`,
`CodePath`, `AtomLimit`, and `AtomLimitError` for this low-level API.
The selected build also re-exports `OwnedTerm` and `EtfTerm` for its two
scheduled-entry argument forms.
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

The nondefault `test-observability` feature is a dev-composition forward to
the scheduler observer. It lets interpreter tests that use this crate as their
dev-only VM facade select one coherent scheduler/interpreter cfg boundary. It
adds no ordinary-build runtime state or public diagnostic surface.

Generated composition may additionally give the seed a bundle-bound
native-text identity input and stateless backend factory. Its profile, archive
identities, and independently observed feature set are already live facts,
while capabilities and ABI facts remain pending. The seed waits for its actual
capability-gated BIF table, finalizes the identity with the canonical helper
and BIF ABI producers, and asks the factory for one opaque move-only service
owner. That owner becomes the shared environment's sole native-text lifetime
field; sibling schedulers do not construct another service. Separate seed
builds create separate VM stores even for equal plans. An absent or inexact
expectation leaves no owner and does not change execution.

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

In the selected term-kernel build, `Vm::run_scheduled` accepts public
`OwnedTerm` arguments directly and clones only their immutable owner
capabilities into the selected `EntryPoint`. The scheduler imports the complete
batch through the unpublished child's fresh heap scope. Invalid arguments
fail before process publication. `Vm::run_scheduled_etf` uses the scheduler's
portable ETF compiler to build the same independent owners
for callers that already hold ETF trees. `Vm::call` still projects its `Term`
arguments through portable ETF for its one-shot entry. All three paths share
name resolution, exact activated-owner lookup, process admission, and result
egress. A build without the selected feature keeps its existing `Term` entry
path.

## BIF composition

`build_bif_table` begins with inventory registrations, then explicitly extends
the table with linked BIF families. Explicit extension protects the runtime
from linker dead stripping while insert-or-skip behavior avoids duplicate
registrations. The canonical table also includes the scheduler-owned fiber
bootstrap BIF before lowering, so build-time native artifact identity and the
scheduled runtime have the same dense ABI inventory. The historical
five-tuple extension remains conservative explicit/descriptor/normal metadata;
families with meaningful cold metadata, currently `persistent_term`, use the
structured extension path so it survives aggregation.

The selected term-kernel build admits only active lexical inventories and adds
no legacy callback extension. The facade forwards the build selection to every
direct provider that exposes a selected boundary, including ASN.1, crypto,
file, network, list, map, operating-system monitor, password, SSL, logging,
persistent-term, ETS, and the scheduler stack. Each provider therefore owns
the shape of its reachable selected rows; the facade cannot accidentally unify
a default `[Term]` callback with the selected error and term ABI. Jiffy and
Zstd are included in that selected provider closure. Jiffy retains JSON roots
through its process-owned yielding slab. Zstd uses the same lexical yielding
authority for all OTP leaves, then transfers only owned bytes and typed
resources to the bounded blocking pool for OTP's four dirty CPU operations.
Both providers are unconditional facade dependencies. The default facade
registers their legacy callback inventories, while the selected facade admits
only their lexical inventories. No provider-only composition selector can
silently omit either shipped surface.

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

User-supplied module and function names may fail with an atom-table error when
the VM limit is reached or a name exceeds the BEAM atom length limit. These are
ordinary errors, not panics.

## Runtime boundary

`Vm::call` and `Vm::run_scheduled` execute synchronously on the calling thread.
`Vm` enters its current-thread Tokio runtime so leaf async operations can find
an ambient runtime handle. Attributed blocking BIFs use that runtime's blocking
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
