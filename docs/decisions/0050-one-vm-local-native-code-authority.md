# 0050: Use one VM-local native code authority

Status: Accepted (amended by ADRs 0053 and 0054; planning clarified by ADR 0058)
Date: 2026-08-09

ADRs 0053 and 0054 select the integer and scoped term-control products within
this same VM-local service. They preserve its single artifact and binding
owner, original code-server generation authority and production RunLease.
Each product retains its own invocation and performance acceptance gates.

Amended 2026-10-11 by ADR 0054: the bounded counter-loop qualification adds
one source-certified static-BIF operation inside an admitted local region.
It keeps this service, C1/C3 owners, and `RunLease`; activation and performance
acceptance remain pending.

Amends: ADR 0024 (default-on legacy JIT), ADR 0038 (AOT native artifacts), ADR
0042 (native execution products and generation bindings), and ADR 0044
(per-artifact native text ownership).

Relates to: ADR 0009 (unsafe performance paths), ADR 0034 (scheduler-owned
code-load transactions), ADR 0043 (resident and `RunLease` authority), ADR
0045 (same-pid Rust and BEAM execution), ADR 0048 (direct runtime authority
cutovers), ADR 0049 (the C1 holder cut), and the
[native execution contract](../design/native/native-execution-contract.md).

Planning amendment: [ADR 0058](0058-deliver-interop-and-performance-together.md)
retains the native service and binding contract. Interpreter same-pid apply is
an earlier independent consumer and does not require native artifact admission.
Broad generated execution consumes its established process handoff.

## Context

ADRs 0042 and 0044 select the right identity and ownership layers: one closed
native product, VM-neutral text artifacts, exact committed module generations,
and one-shot generation bindings. P1 and P2 prove safe object loading and
independent sealed mappings. P3 and P4 remain inactive.

The current executable JIT path has several lifetime authorities. A
process-global factory, a thread-local hook, per-scheduler compiler modules,
raw published targets, a process-global address binding registry, per-hook
dispatch tables, and a retirement graveyard jointly keep text callable. That
shape cannot prove which VM, module generation, or artifact owns a raw address.
It also pays compilation and mapping costs per hook and makes multiple DREAM
VMs depend on ambient process state.

The replacement should not wait for every future statepoint and call form, but
it also cannot preserve the owning-term product across C1 or execute before C3
owns the resident and run authority. There is a narrow post-C1, post-C3
local-call region whose lifetime, execution-word roots, `RunLease`, yield, and
semantics can close first. Routes outside that surface already have a correct
interpreter. Keeping the old JIT lifetime system for those routes would turn a
temporary coverage gap into permanent dual authority.

## Decision

### One service owns native text and the binding directory per VM

Each `Environment` owns one `NativeCodeService`. The VM composition root
constructs it by value and gives schedulers narrow handles to that same
service. No process-global singleton, thread-local hook, per-scheduler text
owner, raw-address publisher, or host-wide cache participates in native code
lifetime.

The service owns:

- one bounded, non-evicting P3 `TextArtifact` store for this VM;
- one exact P4 binding directory keyed by unforgeable current or old generation
  capabilities received from the code server, with one generation owner and
  exact artifact views beneath that owner;
- one sole code-server admission grant per generation owner, with each later
  artifact view revalidating that retained admission against the exact
  callable, paired service, and current or open-old route;
- one exact binding view transaction for each admitted artifact and generation
  owner;
- a bounded compiler and maintenance worker that performs expensive key,
  object, load, and store work away from scheduler threads; and
- exact counters for requests, misses, builds, mapped and metadata bytes,
  refusals, bindings, active leases, teardown, and terminal failures.

The code server remains the sole owner of module-generation lifecycle, current
and old status, callable admission, replacement, purge, retirement, and each
exact module/literal owner. Its post-commit capability keys one service
binding; the service does not mirror a generation directory, mint generation
identity, or take literal ownership. A native activation,
suspended continuation, or process-owned parent continuation owns each
outstanding `CodeBindingLease` minted from that binding. The service owns the
binding entry and exact accounting, not the outstanding leases themselves.

Artifact identity remains VM-neutral. Store membership and bindings are
VM-local. Identical bytes loaded into two VMs may share identity facts but do
not share storage, binding, generation lifecycle, or teardown authority.
Host-wide deduplication remains later work and cannot add cost to the one-VM
path.

P3 store-ownership and P4 capability-keyed binding proofs may be prepared
before C1 or C3 while they remain unreachable. Those proofs do not admit the
current owning-term execution product. Production binding opens only after C1,
the complete C3 resident cutover, and the initial C5 local-region packet
described below.

### P3 has one visible terminal for every admitted build

The P3 store admits an exact prepared build only after capacity for its
declared count, mapped bytes, and metadata bytes is reserved. A store miss does
not clone a complete persistent artifact key or compile on a scheduler thread.
The scheduler submits a compact hot request whose expensive key and prepared
build are produced by the bounded worker.

Every admitted build reaches exactly one visible terminal. In particular:

- store close terminalizes a build even when its worker still holds a permit;
- an RAII terminal guard covers the final insertion boundary so panic or
  abandonment cannot leave resident text invisible to waiters or accounting;
- mapped, metadata, and transient build-outcome bytes enter accounting when
  their physical owners are created, not only after final insertion;
- cancellation, worker failure, duplicate completion, capacity refusal,
  close, panic containment, and VM teardown wake or classify every waiter
  exactly once; and
- final map destruction follows the P1 and P2 proven-drop or unconfirmed-
  unwind terminals without inferring success from `Drop`.

No background owner, permit, waiter, artifact, or accounting scope survives VM
teardown.

### P4 binds only after the generation transaction commits

The code server first commits the complete code-server, NIF, dispatch,
module-generation, and epoch transaction and remains the owner of that
generation's lifecycle. Only then may its exact committed-generation
capability authorize the first `BindingOpen` in the service directory to join
an admitted `TextArtifact` to a generation owner. The service may add exact
artifact views to that owner only after reserving view metadata and
revalidating the retained admission under the code-server lock. Failed load,
`on_load` failure, supersession, stale epoch, purge, or binding refusal cannot
publish a partial native target.

Current and old generations receive distinct generation owners even when their
source or text bytes are identical. One generation owner may back multiple
exact artifact views, each retaining its own artifact, packet, and definition.
A dormant fun retains generation identity but no callable lease. Native
invocation first obtains the ordinary callable-generation lease, then a
`CodeBindingLease` for the selected exact view. Each entered native region
owns that view, its text and generation owner through return, exit, exception,
yield, suspension, takeover, or resume. Same-view fused recursion may share
the view identity, but every suspended region and process-owned parent
continuation retains the exact lease needed to resume.

The code server closes callable generation admission before purge or
replacement. The service then closes the keyed binding and waits for or
terminally classifies the leases owned by activations and continuations before
unbinding and releasing the artifact. VM teardown applies the same order. A
counter, dispatch entry, raw address, generation number, or service-owned
accounting row is never a lifetime lease.

### The first native surface is deliberately exact

The first production cutover occurs only after the complete C1 execution-word
and B5 durable-holder switch and the complete C3 resident switch. At that
point production `RunLease` is the sole authority that can enter interpreter,
GC, yielding BIF, native, inspection, close, or transfer execution. Before the
native cutover, one initial C5 local-region packet selects the exact C1- and
C3-compatible `NativeExecutionProduct` identity and its persistent
discriminant. This ADR deliberately does not invent that product's ABI number
or name. The C5 packet also closes:

- exact runtime, code, frame, entry, and context provider versions;
- canonical statepoint schema identity and an independent runtime verifier;
- `ExecutionWord` roots and compact process-owned spill publication with no
  owning `Term` input, output, helper, or frame field;
- exact reduction charging, interrupt observation, yield publication, and
  resume without replay;
- typed return, raise, deopt, stop, and refusal exits;
- consumption of one production `RunLease` into the native activation, its
  exact return when the region exits, yields, or suspends, and consumption of
  a fresh lease before any resume; and
- code-binding leases owned by each active, yielded, or suspended admitted
  region.

Only then does the first switch admit code-server-committed, scheduled local
definitions reached through:

- local `Call`;
- local `CallOnly`;
- a local `CallLast` after its frame action is collapsed into the admitted
  call; and
- same-binding fused recursion that preserves the exact binding lease and
  scheduled process authority.

The ABI 3.1 counter-loop amendment is rejected under ADR 0054: it improved the
maintained counter row by about 2.2 percent without establishing generated
activity on the full row. Its generated static `counters:add/3` operation
helper is deleted and grants no remaining admission. External and dynamic
call routes retain their existing product-specific boundaries.

Admission requires exact equality with that selected C1- and C3-compatible
product, manifest and provider validation, a verified minimum statepoint
certificate, the committed generation and epoch, a published binding, and the
current scheduled process. Admission consumes that process's production
`RunLease` into the native activation; no service handle, binding lease, or raw
entry can substitute for it. A miss or refusal keeps the lease on the
independent interpreter path without entering native code. Yield or suspension
publishes the complete continuation and returns the consumed lease before
queue or park publication; resumption consumes a newly minted lease.

`LegacyOwningAbi12` is ineligible for the VM-local production service. Slice
5b inside C1 has already removed its owning-term runtime authority and disabled
generated execution. The later native switch deletes the remaining legacy product tag,
persistent discriminant, manifests, provider admission, feature composition,
fixtures that claim executability, and compiler entry paths. Legacy objects
may remain only as explicitly historical test inputs to the safe loader when
they cannot bind or execute.

The selected replacement unsafe product is initially default-off under its
own specifically named feature and fresh ADR 0009 evidence. ADR 0024's current
default-on legacy measurements and `unsafe-jit` composition do not activate
it. A later default-on transition needs an explicit evidence-backed decision,
unless the initial C5 product ADR deliberately supplies that evidence and
amends the default in the same decision.

Every other route is explicitly interpreter-only until a later statepoint and
semantic packet admits it. That set includes external and dynamic calls,
external-only calls, fun entry, host and spawn entry, low-level direct VM calls,
process-aware toggles, direct registration or boot seeding, linked raw AOT,
standalone or run-or-interpret raw entry, and cross-module native dispatch.
Those routes do not retain a hidden legacy hook.

### The cutover deletes the old lifetime system

P3 and P4 may be built and tested while unreachable before C1 or C3, but they
never run beside the legacy hook to compile or map the same production
request. C1 cuts every reachable holder to the selected owner law, removes
owning-term native admission in Slice 5b, and keeps all generated execution
disabled. C3 then cuts resident, queue, and execution authority to production
`RunLease`.
Only when that order and the exact C1- and C3-compatible local surface pass the
initial C5 activation gates does ADR 0048 permit one production switch. That
switch:

- routes every admitted call through the VM-local service;
- routes every nonadmitted call explicitly to the interpreter;
- deletes the global factory and binding registry;
- deletes the thread-local hook;
- deletes per-scheduler compiler text ownership and dispatch lifetime;
- deletes published raw-target and address-lookup authority;
- deletes the retirement graveyard and any selector between old and new text
  owners; and
- deletes `LegacyOwningAbi12` and every residual path that can admit, bind, or
  execute it.

The legacy hook has no production admission after 5b. Deletion at this later
switch removes residual implementation and stale-artifact scaffolding, not a
second live backend.

Feature-off execution remains interpreter-only. It is a semantic oracle and
supported tier, not a compatibility backend for the deleted lifetime system.
Rollback returns to the coherent pre-cutover revision.

### AOT enters through the same service

A later retained AOT artifact contains the same C1- and C3-compatible closed
object and manifest product selected by the initial C5 packet. Loading it
submits the same persistent artifact key, store admission, generation commit,
`BindingOpen`, and lease protocol as a JIT-produced object. It cannot publish
a linked raw address, bypass the VM-local store, revive the owning-term
product, or invent a second binding directory.

This keeps deterministic AOT inspection useful for compiler analysis while
making every resulting optimization available to the shared JIT lowering and
lifetime path. Public AOT packaging, cross-process sharing, and broader native
products remain later decisions.

### Activation evidence

The direct switch requires:

- exact P3 reservation, build, wait, refusal, close, panic, accounting, and
  teardown fault tests;
- P4 current and old generation, reload, soft and hard purge, stale open,
  duplicate open, exhaustion, shutdown, and two-VM isolation tests;
- proof that C1 is complete, generated execution is disabled across its
  cutover, and no owning-term product can bind or execute afterward;
- proof that C3 is complete, production `RunLease` is the sole execution
  authority, and every admitted native activation consumes it, returns it
  exactly once through return, yield, suspension, refusal, or terminal exit,
  and consumes a fresh lease before resume;
- one exact C1- and C3-compatible product identity, provider tuple, statepoint
  schema, runtime verifier, entry and context ABI, and persistent
  discriminant;
- local `Call`, `CallOnly`, collapsed `CallLast`, and same-binding recursion
  fixtures through verified roots, return, exception, reduction yield, resume,
  interrupt, deopt, stop, and supported fallback;
- proof that every nonadmitted route selects the interpreter and cannot reach a
  legacy raw target;
- one binding lease across every active or suspended admitted region;
- proof that the code server alone owns generation lifecycle and the exact
  module/literal owner, the service directory is keyed by its exact
  capabilities, and activations and continuations rather than the service own
  every outstanding binding lease;
- load-tolerant counters for compiler requests, builds, mappings, bytes,
  bindings, leases, hits, misses, refusal, and teardown;
- representative throughput and retained-memory evidence showing that the
  service does not duplicate per-scheduler compilation or mapping;
- targeted checks for branch checkpoints, followed by `just gate` and workspace
  nextest on the integrated production candidate under the
  [working loop](../process/loop.md); and
- the one final integrated preflight required by ADR 0048.

## Consequences

- One VM has one service for native mappings and exact generation-keyed
  bindings across all schedulers.
- Multiple VMs no longer depend on global or thread-local native lifetime.
- The first native coverage is narrower, but every unsupported route has an
  explicit correct interpreter result rather than a second JIT authority.
- The native production switch follows C1 and cannot execute an owning `Term`
  product. It also follows completed C3 and consumes production `RunLease`.
  P3 and P4 proof work may still proceed earlier while unreachable.
- The code server retains generation lifecycle and exact module/literal
  ownership. The service owns keyed bindings, while activations and
  continuations own their leases.
- The first replacement product is default-off and cannot inherit the legacy
  product's default-on evidence.
- Expensive key and build work leaves scheduler threads, and store accounting
  covers bytes from physical creation through final release.
- AOT and JIT share the same artifact, publication, and lifetime service.
- Broader native coverage can be added one statepoint-certified semantic
  vertical at a time without reopening text ownership.

## Alternatives rejected

- **Keep one compiler per scheduler.** It duplicates work and mapping lifetime
  and cannot express one VM-generation binding owner.
- **Use process-global or thread-local authority.** It breaks multiple-VM
  isolation and makes lifetime depend on ambient execution context.
- **Retain the legacy hook for uncovered routes.** It would preserve every
  authority this decision removes and turn coverage into a permanent selector.
- **Publish raw linked AOT entries.** A raw address has neither artifact nor
  generation lifetime and would fork the JIT and AOT code paths.
- **Wait for every future statepoint before cutting over text ownership.** The
  minimum C1- and C3-compatible local-region statepoint, `RunLease`, and yield
  contract closes the first surface; the interpreter preserves correctness
  elsewhere while broader statepoint work proceeds.
