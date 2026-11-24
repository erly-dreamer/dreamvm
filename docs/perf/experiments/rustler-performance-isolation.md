<!-- Maintainer-only performance audit. Public guidance lives in
docs/guides/rustler-vs-native.md. -->

# Rustler compatibility performance isolation

## Outcome

The final source and runtime-path audit found no scheduler wait on a dirty body,
supported Rustler callback under the compatibility runtime locks audited here,
reduction-accounting defect, or Rustler cost leaking into ordinary BEAM or
DREAM-native dispatch. The compatibility path is deliberately not free:
normal Rustler calls create one call arena and establish exact module-generation
authority, while dirty calls additionally detach their arguments, enter a
bounded worker lane, rehydrate a worker arena, and detach the completion.

This is a path and ownership audit, not a universal latency claim. DREAM does
not yet have one honest microbenchmark that subtracts a pure-BEAM loop and then
compares otherwise identical empty DREAM-native and Rustler bodies through
fully assembled executables. The existing focused instruments answer the
important component questions without pretending their separate results can be
added into such a ratio. Add an adapter-to-adapter wall-clock row only when a
real optimization needs that adjudication.

The audit is source-locked to OTP 29.0.1 and the `rustler` and `rustler_codegen`
0.37.4 artifacts named in
[the Rustler completion ledger](../../plans/rustler-shim-ledger.md#audit-authority-and-status-language).
The checked upstream contracts are:

- OTP `erl_nif.c::enif_consume_timeslice` and the normal and dirty NIF
  dispatch paths;
- Rustler's `schedule::consume_timeslice`, `Decoder`, `Encoder`, and
  `NifReturnable` calls; and
- Rustler Codegen's generated decode/body/return order.

The matching DREAM anchors (pre-Wave-6 `dreamvm-interp` / `dreamvm-rustler-macros`
now map onto `dreamvm-core-exec`, `dreamvm-core-bif`, `dreamvm-bif-macro`, and
`dreamvm-rustler-shim`) are the generated wrappers, exact-generation call
boundary in `dreamvm-core-exec` / `dreamvm-core-bif`, the dirty companion
dispatch, and the call arenas in the `rustler` facade. The focused behavior
anchors are `rustler_consume_timeslice_charges_the_live_process_budget` and the
shim's `smoke` test suite.

## What each path pays

| Path | Boundary work | Scheduling and accounting |
| --- | --- | --- |
| Pure BEAM call | Bytecode call/return only; it never enters the Rustler arena, resource-generation, or dirty-worker adapters. | Interpreter reductions and ordinary scheduler boundaries. |
| Empty DREAM-native normal call | Linked BIF lookup, descriptor evaluation, panic boundary, and direct body/return conversion. A stateless entry needs no Rustler companion table. | Caller scheduler; declared descriptor cost plus explicit body charges. |
| Empty Rustler-compatible normal call | The shared linked BIF path, a process-aware `Env` dispatch path, argument rooting in one call arena, Rustler decode/body/return conversion, result promotion, and an exact module-generation capability frame. Direct register arguments are first copied into an argv vector because the live environment mutably borrows the process. | Caller scheduler; a fixed one-reduction compatibility descriptor plus normal `consume_timeslice` charges. |
| DREAM-native dirty call | Owned-argument handoff to the bounded dirty lane and completion handoff back; the body receives a cooperative cancellation token. | Worker thread after admission; caller is parked. Saturation raises `system_limit`. |
| Rustler-compatible dirty call | Scheduler-side term detachment, bounded admission, worker-side call-arena rehydration and Rustler conversions, then completion detachment and scheduler-side resumption. Exact VM, process, and resource capabilities are passed separately. | Worker thread after admission; fixed one-reduction descriptor. Stock-compatible run-to-completion deliberately ignores DREAM's synthesized cancellation token. |

The normal adapter roots each raw argument because Rustler's `Term<'call>` and
custom `Decoder` implementations may retain call-scoped views during the body.
That does not imply a deep copy of every value. Direct binaries borrow their
rooted backing, arena terms share the substrate's immutable children, and
normal completion promotes the selected root rather than encoding and decoding
it a second time. Owned results and codecs that promise ownership still
allocate as their contracts require.

The dirty path necessarily crosses an ownership boundary twice. Large compound
arguments and results therefore deserve application-level measurement before a
call is moved dirty solely for throughput. The handoff is still preferable to
blocking a scheduler with genuinely long or blocking work.

## Reductions and body ownership

Every shim-lowered Rustler registration has an explicit descriptor cost of one
with `DispatchDescriptorAndBody` ownership. This is stock-compatibility
provenance, not a claim that every Rust body performs equal physical work and
not an input to DREAM-native calibration overlays.

For a normal call, `consume_timeslice(env, percent)` clamps the release input
to `1..=100`, charges `40 * percent` reductions from OTP's 4,000-reduction
context, and reports whether the caller has exhausted its budget. The
descriptor is charged before dispatch, while `consume_timeslice` charges the
live process immediately inside the body, so neither is lost or charged twice.
On a dirty worker it is a no-op and returns `false`, matching OTP.

Rustler's generated conversion order is decode, body, then return conversion.
DREAM runs all three inside the same Rustler call boundary. It does not invent
separate reduction estimates for custom decoders or encoders. A normal NIF
whose conversion or body work scales materially must cooperate with
`consume_timeslice`, remain bounded by input policy, or become dirty. In
particular, `Env::binary_to_term` can perform substantial iterative work up to
DREAM's 32 MiB ETF size bound; the compatibility baseline does not make that
work preemptible.

## Cancellation and scheduler blocking

Normal Rustler bodies, load callbacks, resource destructors, and resource-down
callbacks execute as trusted in-process scheduler work. DREAM contains unwind
panics at their supported boundary, but cannot preempt arbitrary Rust or
prevent user code from blocking, spinning, aborting, invoking unsafe code, or
waiting on I/O. Those bodies must remain bounded and non-blocking.

DREAM itself does not wait for a dirty body while holding a scheduler thread.
Dirty process reads and effects use narrow request/reply channels handled by
the owning scheduler; the worker waits, not the scheduler. The dirty admission
pool is bounded. Once admitted, a Rustler body runs to completion even if its
caller exits or drops the completion, and its admission permit remains owned by
that work. This preserves the upstream contract and prevents unbounded worker
creation, but it also means abandoned Rustler work can consume finite dirty
capacity until it returns. DREAM-native dirty functions can instead check their
`CancelToken`.

The runtime locks on the compatibility path guard short snapshots and state
transitions. A scheduler may briefly contend for one of these locks, so the
claim is bounded critical sections rather than lock-free dispatch:

- a normal linked Rustler call resolves the exact current or old module
  generation, then drops the code-server lock before application code runs;
- dirty handoff transfers the resolved capability into the worker;
- resource values use typed `Arc` leases after generation validation rather
  than a global lookup on each dereference; and
- module-load begin and finalize steps hold the code-server lock separately,
  while automatic registration and the user load callback run outside it.

Load and reload are cold lifecycle operations rather than per-call work. The
callback itself still runs on the real `load_nif/2` caller's scheduler and must
obey the same bounded-work rule as a normal NIF.

## Compatibility isolation

Rustler-only work is selected by linked registration provenance:

- pure BEAM execution never creates a Rustler call arena or capability frame;
- ordinary DREAM-native functions use their direct descriptor and signature
  path;
- the optional Rustler dirty companion table is absent when an executable has
  no linked dirty Rustler registrations; and
- exact module-generation resource authority is established only for
  Rustler-authored `Env` calls.

The term, scheduler, code-server, ETF, and native-resource substrates are
shared improvements. Their general existence is not adapter overhead. The
compatibility-only argument rooting, Rustler conversions, exact-generation
frame, and run-to-completion dirty handoff are the intentional deltas.

## Reproduce the evidence

Run behavior and ownership checks before interpreting timing:

```console
cargo nextest run -p dreamvm-interp \
  rustler_consume_timeslice_charges_the_live_process_budget
cargo test -p rustler --test smoke --features nif_version_2_16
just ported-nif
```

The interpreter check pins descriptor-plus-body charging through the live
process budget. The shim smoke suite covers normal/dirty scheduler
classification, the dirty timeslice no-op, bounded admission, caller exit,
dropped completions, resource generations, and load transitions. The
ported-NIF oracle compares unchanged stock-Rustler source, the DREAM shim, and
the hand-written DREAM-native port on one result corpus.

Use the existing component instruments when a profile points at a particular
cost:

```console
cargo bench -p dreamvm-nif --bench b2b3_conversion
cargo bench -p dreamvm-resources --bench b6_resource_contention
scripts/perf-subsystems.sh
```

They isolate codec ownership and allocation, resource contention, and ETF
subsystem behavior respectively. The retired owning-term dispatch instrument
remains in Git history and does not measure the selected process-owned entry.
Their results are not an empty-call Rustler/native ratio and must not be added
together.

For a shipped application comparison, compile the same BEAM caller and payload
corpus against two executables that differ only in the linked Rust
implementation. Include a pure-BEAM control loop in each executable, alternate
the native and Rustler samples AB/BA on a quiet host, retain every observation,
and subtract only the matching executable's control. Keep module load/reload
timing separate from steady-state calls. Follow
[quiet-host measurement](../quiet-host-measurement.md) for host checks and
noise handling.

## Decision and later triggers

The compatibility path is accepted as isolated and source-compatible. No
runtime change or new benchmark framework is justified by this audit.

Reopen measurement when a real profile identifies one of these candidates:

- cache the exact-generation call capability only if the per-call code-server
  snapshot is measurable under realistic reload behavior;
- measure large dirty compound-term handoff before changing detachment or
  arena representation; or
- add a fully assembled pure-BEAM/native/Rustler empty-call comparison when an
  adapter optimization needs a wall-clock acceptance test.

Any such change must preserve the same-source oracle, scheduler fairness,
generation correctness, and the compatibility-only isolation above.
