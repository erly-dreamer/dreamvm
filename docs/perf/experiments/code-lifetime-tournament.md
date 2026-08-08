# Code-lifetime protocol tournament

- **Lever**: Separate immutable native text from VM-generation bindings, then
  prove active, suspended, exit-record, statepoint, and exact-generation
  quiescence with move-only leases.
- **Status**: Retained safe-Rust shadow protocol and ADR 0044 evidence plan. No
  production text sharing, native publication, independent text reclaim, or
  purge completion.
- **Decision**: ADR 0044 selects a custom per-artifact Cranelift provider, a
  sole-owner `TextArtifact` handoff, and one bounded non-evicting VM-local
  store. The shadow host store, one-VM mutex, and per-token `Arc` shape remain
  counterfactuals and are not selected production layouts. Do not promote
  either shadow authority.

## Question

The live JIT currently couples native text and VM-local binding lifetime in one
per-scheduler-thread compiler hook. Each hook owns a `JITModule` backed by an
arena with a 1 GiB virtual reservation. The arena does not independently
reclaim one function's text. Identical source compiled on another scheduler or
for another VM therefore produces another text allocation.

The AOT path has the opposite physical ownership. Linked registrations name
immutable text for the executable lifetime, while each installed entry still
needs VM-local literals, helpers, imports, dispatch slots, epochs, and exact
module-generation semantics.

RA-7 asks whether both producers can eventually use one lifetime protocol:

1. an immutable, VM-neutral `TextArtifact` authority that solely owns its
   mapping; and
2. a VM-owned `CodeBinding` authority that leases text and owns every
   generation-sensitive value.

The first slice is a state-machine and accounting tournament. It deliberately
does not change the current compiler, code context, dispatch table, static
catalog, process layout, or interpreter/JIT entry path.

## Current authority map

- Dynamic machine text: scheduler-thread TLS `CraneliftLeafJit` and its
  `JITModule` arena own text. Text remains allocated until compiler or thread
  teardown.
- Linked AOT text: the process-wide immutable static registration inventory
  names text. The executable owns the bytes and DREAM does not reclaim them.
- Current and old BEAM code: VM `CodeServer` owns load, delete, current/old,
  and purge transaction state.
- Current external dispatch: VM `ModuleRegistry` owns the current
  `DreamModule` route.
- JIT invalidation: VM `code_load_epoch` names a VM-wide change, not an exact
  module generation.
- Exact JIT cache identity: per-hook `CacheKey` names source generation,
  function, and arity.
- Current native MFA publication: per-hook `DispatchSlot` owns a slot-local
  publication generation.
- Runtime binding material: caches, static entries, and slots retain
  `Arc<CodeBindingGroup>`. It has no explicit VM-domain identity or binding
  lifecycle state.
- Active native call: a Copy raw `NativeCodeHandle` contains text and context
  pointers. The retaining `Arc<PublishedNativeTarget>` is not carried across
  the machine call.
- Parked native recursion: pointer-free module and interpreter state is
  retained. Resume re-resolves, with no exact binding or text lease.

The raw Copy handle is an explicit production blocker. The current ownership
shape depends on hook affinity, epoch synchronization, cache and slot
retention, the retired-function graveyard, and arena text lifetime. Reentrant
deoptimization makes this lifetime difficult to prove from the type. This is
not evidence of a use-after-free, and the shadow does not claim to fix one.

## Comparison boundary

The nondefault `code-lifetime-tournament` feature compiles two explicit,
caller-instantiated authorities in `dreamvm-jit-cranelift`:

- `TextArtifactStore` is a bounded, non-evicting host-store candidate; and
- `CodeBindingTable` is one VM-domain and table-instance authority.

`BindingTableId { vm, instance }` is public navigation and observation only.
Every constructed table mints a private allocation-identity provenance. Tokens
and binding IDs retain that provenance, and every consuming table authenticates
it before route, generation, or entry lookup. Two tables constructed with the
same public values and the same route and binding-generation sequence therefore
cannot exchange tokens or IDs. The public values never act as a capability.

There is no process-global singleton, hidden registry, production call site,
process field, compiler hook, dispatch branch, or runtime counter. Feature-off
code contains no tournament store, lock, `Arc`, field, branch, or counter.

The `code-lifetime-tournament-loom` feature replaces synchronization only in
the shadow module. It does not apply a global `cfg(loom)` to Tokio or the
Cranelift dependency graph.

The host-store locality is now a retained comparison, not the P3 selection.
ADR 0044 P3 roots one distinct store in each VM's shared scheduler
`Environment`. Equal identities in two VMs prove compatibility without
sharing mapping provenance or an artifact `Arc`. Host-wide sharing remains a
continuation question.

## Shareable text identity

`ShareableTextIdentity` retains the complete canonical serialization of the
`PersistentArtifactKey`, not its digest alone. Converting it to an exact boxed
byte slice removes opaque key capacity from the shadow accounting. The
identity also retains a strictly ordered definition closure. Each definition
carries:

- its `NativeFunctionIdentity`;
- the exact `NativeEmissionRecipe`; and
- a strictly ordered direct-dependency list.

A direct target is eligible only when it is another definition in the same
closed inventory or a stable runtime trampoline with a canonical symbol and
ABI fingerprint. Every local target visible in a wrapper recipe must also
appear exactly in that definition's direct-dependency list. A tail or fused
wrapper therefore fails when its body is omitted or a different body is
declared. VM-local addresses, dispatch-slot addresses, and unknown targets
make the artifact ineligible. Missing local definitions, duplicate or
unordered definitions, duplicate or unordered dependencies, and recipes that
do not match their definition identity fail before store admission.

Canonical key bytes, definition count, dependencies per definition, recipe
members per definition, and trampoline-symbol bytes have explicit hard caps.
Definitions, dependencies, keys, and trampoline symbols use exact boxed
storage. Recipe member vectors are shrunk and their observed capacity is
charged. A pathological single identity cannot bypass the store metadata cap.
The shadow limits are 256 KiB of canonical key bytes, 16,384 definitions,
16,384 dependencies or recipe members per definition, and 4 KiB per stable or
rejected direct-target string. They are safety bounds for this tournament, not
selected production tuning values.

This is stricter than the current live-JIT source key. It prevents a text hit
from silently reusing code whose direct targets were bound for another VM or
module generation. A digest can accelerate lookup later, but full key and
closure equality must still decide identity and fail loudly on a collision.

AOT and JIT products share only when their full producer dimensions and closed
text dependency contracts are equal. The focused suite proves that distinct
producer dimensions remain distinct even when raw BEAM identity is equal.

## Text artifact protocol

The candidate state machine is:

```text
absent -> Building -> Validated -> Published -> Retiring -> absent
                    \-> Rejected
```

The store lifecycle is separately:

```text
Open -> Closing -> Closed
```

These states have different authorities. Store `Closing` rejects new builds.
It does not itself prove that a retiring artifact is quiescent.

### Bounded non-evicting admission

An absent build declares and reserves one entry plus its maximum payload
budget under the store lock before compilation work begins. Accounted payload
bytes include machine text, descriptors, source maps, and relocations.
Admission also charges the identity's exact owned heap extent against a
separate metadata cap. Admission fails explicitly when the entry, payload,
metadata, or bounded-outcome cap would be exceeded. No `Building` entry is
created on failure.

The store preallocates and accounts the observed capacity of its entry vector
and fixed outcome-slot vector. Its fixed metadata charge is the mutex payload,
entry capacity extent, and outcome capacity extent. Each outcome slot stores
the build ID, joiner count, and terminal result inline. This avoids a
per-build outcome allocation and places even retained terminal results under
an explicit cap.

An exact published hit remains legal at capacity. A same-key request that
finds `Building` receives a join handle and does not compile again. The join
handle retains the bounded slot by build ID, so it observes exactly one
deterministic result even after a rejected entry is removed from the store.
The terminal slot is released when its last join handle drops. It is not
looked up by artifact key and is therefore not a negative cache. If all slots
are retained by live builders or terminal join handles, another absent build
bypasses with an explicit outcome-cap result.

The first candidate does not evict. Cancellation, backend rejection,
validation rejection, oversized output, store close, and final reclaim release
their payload and identity metadata exactly once. Rejection leaves no
negative-cache entry. A later request can retry admission when a bounded
outcome slot is available. Output smaller than the declaration releases the
slack at publication; output larger than the declaration is rejected.

Late VM compilation may still publish compatible VM-neutral text in the host
store. Its older VM publication token cannot replace a newer VM generation.
This separates useful host work from stale VM authority.

At store close, pending builders receive `StoreClosed`, published entries
become `Retiring`, and new leases are refused. A retiring entry is removed only
after its binding and active text leases are gone, and the reclaim event is
counted. There is no resident `Reclaimed` entry. This logical shadow removal
does not claim that the current `JITModule` can free those bytes or that linked
executable text becomes unloadable.

## Code binding protocol

A binding ID retains the privately minted table provenance, module identity,
exact module generation, and monotonic binding generation. Its public table ID
accessor reads the provenance's observational VM domain and table instance. A
move-only publication token retains the same provenance and snapshots the
module generation and current route generation before compile work.

The candidate state machine is:

```text
publication -> Current -> Old -> SoftPurgeChecking -> Old (abort)
                              \-> Purging -> Retired -> absent
                   Old -> Purging (hard purge)
```

Publication is committed directly to `Current` under one table lock. Staging
and reclaim remain transition counters, not public resident states. A stale or
foreign token creates no binding. Reload atomically changes the prior `Current`
binding to `Old` and inserts the new `Current` binding. A third generation is
rejected while an old binding remains. Generation exhaustion fails rather than
wrapping and reusing an earlier authority.

External and dynamic entries resolve the VM-local current route. An exact old
entry remains eligible until purge closes that binding's entry gate. Native
local calls inherit the activation's exact binding without another lookup,
`Arc` clone, or reference-count operation.

Tracing and debugger takeover use an independent observability entry gate.
They do not pretend to retire a binding. Likewise, VM `Closing`, binding
`Purging`, text `Retiring`, and store `Closing` remain separate states.

## Lease proof and purge

One non-Clone `ActiveFrameLease` is acquired at the outer native entry. It
owns one active text lease and can move exactly once into:

- `SuspendedBindingLease`, which resumes the same binding or materializes and
  releases it; or
- `ExitRecordLease`, which retains the binding until the typed exit record is
  consumed.

`StatepointLease` and `ExactGenerationLease` are opaque RA-6 blockers in this
slice. They model the future proof without defining the statepoint inventory,
root subsite, or process root implementation owned by RA-6.

Soft purge first changes `Old` to `SoftPurgeChecking` without changing the old
route slot or route generation. A nonempty quiescence check atomically restores
`Old`, including exact-old entry eligibility. A successful check commits
`Purging`. Hard purge commits `Purging` immediately and lets the caller scan or
terminate holders. Checking, restored-old, and committed-purging bindings all
continue to own the route's old slot, so no third generation can publish while
the transaction is pending or after a soft abort.

`Purging -> Retired` requires all move-only authorities to be absent:

- active frames;
- suspended continuations;
- unconsumed exit records;
- statepoints; and
- exact-generation term references.

The table derives its live counts only from construction, transfer, and drop
of those tokens. A diagnostic counter snapshot is not accepted as an external
quiescence proof. Retirement atomically clears the old route slot and advances
its generation, making earlier publication tokens stale. Reclaim then removes
the `Retired` entry and drops its text lease; `Reclaimed` is an event counter,
not a resident binding state.

## OTP routing authority

The protocol follows the pinned OTP source and reference manual:

- current and old module generations may coexist;
- fully qualified and dynamic calls resolve current code;
- local execution already in old code remains on that exact generation;
- soft purge aborts while a process refers to old code; and
- hard purge scans and terminates holders before completing purge.

The local authorities are `system/doc/reference_manual/code_loading.md`,
`erts/preloaded/src/erts_code_purger.erl`, the external-call instructions in
`erts/emulator/beam/emu/instrs.tab`, and active-code-index selection in
`erts/emulator/beam/beam_common.c` under the pinned OTP checkout.

The shadow does not weaken these BEAM-visible rules to accommodate native
code.

## Reload, purge, tracing, and shutdown matrix

- Same-key compile race: one builder wins. Other callers join or hit published
  text.
- Different-key cap race: capacity is reserved atomically. The losing absent
  key bypasses. Loom exercises two different keys concurrently against the
  real bounded shadow store.
- Cancel or compiler rejection: the reservation resolves once and the key can
  retry.
- Store close versus build: joiners receive one close or earlier terminal
  result.
- Late compile versus reload: text may publish, but a stale VM token cannot
  publish a binding.
- Reload with active old frame: the old activation retains its exact binding.
  New external calls select current.
- Old local entry versus purge: entry is eligible before checking, rejected
  during checking and committed purge, and restored after a soft abort.
- Third generation versus purge: the old route slot remains occupied while a
  soft check, soft abort, or hard or soft committed purge owns it. Retirement
  advances the route generation before a fresh third publication can succeed.
- External or dynamic call: routing always selects VM-local current
  publication.
- Suspend or typed exit versus purge: a move-only lease blocks retirement
  until resume, materialization, or consume.
- Trace or debugger takeover: the observability gate blocks new entry without
  changing binding state.
- Deoptimization: a future typed exit must transfer the active lease until
  interpreter consumption.
- VM shutdown in the shadow: VM entries and publications close and VM bindings
  drain. Its host text remains available to other shadow VMs. P3 instead drops
  that VM's store roots.
- Two VMs with equal artifact identity in the shadow share one text reference
  but retain distinct bindings, contexts, exports, and generations. P3 proves
  the same identity and binding isolation with distinct VM-local artifacts.
- Generation exhaustion: publication or build fails and never wraps to an old
  capability.

## Counter packet and conservation

The text packet classifies every compile request as a published hit, admitted
builder, same-key join, entry-cap bypass, byte-cap bypass, metadata-cap bypass,
outcome-cap bypass, zero-budget reject, closed-store reject, or generation
exhaustion. Every admitted builder is a live build or terminates as success,
backend reject, validation reject, oversized output, caller cancellation, or
store-close cancellation.

It also records every text transition, current and peak entries, payload and
metadata bytes, fixed vector lengths and capacities, live outcome slots and
joiners, binding and active text lease acquisition/release, and bytes by
JIT-shadow or linked-executable backing. Linked AOT publication is a direct
test case, including producer-key separation and logical byte attribution.

The binding packet records every lifecycle transition, reload, publication
clear, current and exact-old resolution, stale and foreign token rejection,
late text retained after stale VM publication, entry-gate rejection, lease
transfer, typed deopt/yield/error/process-exit record, opaque blocker,
quiescence result, and VM close. Conservation requires:

```text
compile requests = every classified request result
admitted builders = successes + every rejection + live builders
lease acquires = lease releases + live move-only leases
reserved + published + retiring bytes <= configured byte cap
reserved payload = released payload + live payload
admitted identity metadata = released identity metadata + live identity metadata
acquired outcome slots = released outcome slots + live outcome slots
joined builds = released joins + live joins
fixed metadata + live identity metadata <= configured metadata cap
live entries <= configured entry cap
```

Diagnostic counters use checked addition and saturate at `u64::MAX`. A public
`saturated` bit records lost precision. The packet rejects a conservation
claim if either counter set saturated or if any equation fails. Counters remain
observations; checked lease and generation state remains the authority.
Binding semantic-material and owner-extent totals have a separate saturation
observation, and the packet likewise refuses an exactness claim when it is set.

## Memory attribution

The packet reports exact requested payload lengths for text, descriptors,
source maps, relocations, semantic material, and binding owner extents. It also
reports the store mutex payload and the length, capacity, initialized extent,
or reserved extent applicable to every shadow store-entry, outcome, VM route,
and binding vector. Definitions, dependencies, canonical keys, recipe members,
and trampoline strings contribute to exact live identity metadata. Store,
artifact-reference, build-permit, and build-join owner sizes are reported
separately because callers, not the store metadata cap, own those handles.

The binding packet reports `size_of` for the table handle, private provenance
payload, mutex payload, publication token, binding ID, binding entry, active
lease, suspended per-process lease, exit-record lease, statepoint lease, and
exact-generation lease. Route and binding vector owners are inside the reported
mutex payload; their allocated capacity extents are reported separately rather
than added a second time. The provenance's `Arc` control block remains in the
explicit unavailable category, but its 16-byte x86_64 Linux payload is counted.

The deterministic example on the current x86_64 host reports:

```text
selected=false
text_entries=1
text_bytes=1920
metadata_bytes=1696
live_outcomes=1
stopped_lease_bytes=72
stopped_100k_bytes=7200000
raw_handle_payload_bytes=16
jit_compiler_owners=4
jit_virtual_reserve_bytes=4294967296
```

The example deliberately keeps one completed join handle alive through packet
capture, so `live_outcomes=1` proves bounded terminal-result retention. Dropping
that handle releases the outcome slot.

The 72-byte stopped value is the current x86_64 Linux shadow
`SuspendedBindingLease` owner,
not a selected compact token and not a universal production process field. The
packet decomposes it into the table `Arc` pointer, exact binding ID, activation
kind, optional exit kind, active text lease owner, and layout padding. The
shadow adds zero bytes to every production process. A future continuation
would pay a token only while a native activation is actually stopped.

The platform-qualified regression pins the exact decomposition to 8 bytes for
the table `Arc`, 32 for the binding ID, 1 for the activation kind, 1 for the
optional exit kind, 24 for the active text lease, and 6 for layout padding. It
also pins checked projections of 720,000, 7,200,000, and 72,000,000 bytes at
10,000, 100,000, and 1,000,000 stopped processes. Packet construction and
conservation use checked multiplication for those projections.

Promotion requires a separate compact-token tournament at 10,000, 100,000,
and 1,000,000 simultaneously suspended processes. The packet projects the
unselected 72-byte owner at each population so its density cost stays visible.
Candidates must retain exact binding and text authority, add zero bytes to
processes without a stopped native activation, and preserve throughput. The
smallest candidate that satisfies those constraints may be selected; this
shadow owner is not selected by default.

The 16-byte raw-handle value is the known two-pointer payload on this host. It
does not include or prove ownership of the context it addresses.

The current control reserves 1 GiB of virtual address space per live compiler
owner, so four modeled scheduler owners report 4 GiB of virtual reservation.
That is not committed memory or RSS. Current JIT committed pages, arena slack,
linked executable page ownership, and backend-independent reclaim remain
production promotion questions, not shadow-owned residency relabeled as exact.
Within the shadow model, only allocator headers, allocation alignment, and
`Arc` control blocks remain unavailable. The packet does not fabricate them.

## Focused validation

Ordinary tests cover:

- complete key, wrapper-body dependency, and closed dependency validation;
- direct linked-AOT publication, accounting, and AOT/JIT producer-key
  separation;
- singleflight, deterministic join outcomes, no negative cache, cap admission,
  bounded terminal outcome retention, cancellation, backend rejection,
  validation rejection, oversized output, close, and retry;
- current/old routing, old local entry, external and dynamic current entry;
- same-public-ID cross-table token and binding rejection, including equal
  route and binding-generation sequences;
- reversible soft-purge abort, committed old-slot ownership, hard-purge holder
  blocking, third-generation rejection, and post-retirement token staleness;
- active, suspended, exit-record, statepoint, and exact-generation blockers;
- late publication rejection, tracing gate, VM shutdown, two-VM isolation,
  last text reclaim, and terminal generation exhaustion;
- counter saturation observation and counter, payload, metadata, outcome,
  collection-capacity, and memory conservation; and
- the exact x86_64 Linux stopped-owner decomposition and checked 10K, 100K,
  and 1M density projections.

Loom uses only the shadow state machine. It covers same-key singleflight, a
genuinely concurrent different-key race for one real store slot, cancellation
versus close, publication versus reload, entry and suspended/exit leases versus
purge, shutdown versus publication, competing-token ABA rejection, two-VM
isolation, and final text reclaim. It has no compiler or backend dependency and
does not execute native code.

## ADR 0044 focused evidence sequence

The next evidence uses the real backend owner rather than extending the shadow
with another simulated mapping. P1 through P4 remain separate review packets.

### P1: provider, handoff, and OS reclaim

The P1 fixture compiles one committed real multi-definition `.beam` closed
graph produced with the `mise.toml`-pinned OTP through one fresh Cranelift
0.133.1 `JITModule` and the custom provider. It records the two temporary
backing references, finalizes, validates every finalized definition address as
a checked offset, drops the module, succeeds at `Arc::try_unwrap`, and moves
the backing into one unpublished artifact draft. Test-only ownership counters
must show no provider or artifact-builder backing after handoff.

The baseline x86_64 Linux test runs in an isolated child. An OS query observes
the complete reservation and exact executable intervals after finalization.
After module drop and handoff, a test-only outer lease retains the by-value
artifact draft without cloning its backing and keeps every interval mapped.
Dropping the final outer lease makes the reservation and every segment absent
from the OS map. The child retains only numeric coordinates for the final query
and never dereferences them. Counter equality without the OS observation fails
the proof.

Fault injection covers reservation, each allocation kind, graph definition,
Cranelift relocation and finalization, protection, instruction-cache and
pipeline synchronization, pointer-to-offset conversion, escaped backing
detection, and handoff. Every post-reservation P1 failure must produce the same
final OS absence. A caught finalization panic uses a fresh module and cannot
poison or leak a later job.

### P2: sealed graph and exact ledger

The P2 fixture checks all definition, segment, protection, page, allocation,
padding, descriptor, source-map, relocation, and platform-unwind equations.
Mutation removes, duplicates, reorders, overflows, crosses, or misattributes
each inventory family. Every mutation rejects the complete artifact without a
leaseable partial value, and dropping the draft reclaims its mapping.

Local targets must resolve within the artifact's exact definition inventory.
Direct external targets must resolve to the product-declared process-image
inventory with exact symbol, signature, and ABI fingerprint. Another
artifact's address, a VM-local address, an unknown external, and a target
outside its range reject. Public compile proofs reject raw-address
construction, pointer extraction, a `'static` executable view, and cloning the
mapping backing separately from `Arc<TextArtifact>`.

`LegacyOwningAbi12` accepts only typed `NotRegisteredForProduct`. A constructed
registered disposition without independently owned bytes and an RAII guard
rejects. When a later product selects registration, fault injection must prove
partial registration rolls back, final deregistration occurs after the last
code lease, and unmap occurs after deregistration.

### P3: bounded VM-local store

P3 roots one opaque service in each real scheduler `Environment` and proves
that all hooks in that VM observe one store identity. Same-key compilation
singleflights across scheduler threads. Count, reserved, committed, metadata,
and bounded-outcome caps reject before partial admission. Already stored hits
remain usable at capacity. Store refusal, cancellation, and close leave no
partial entry. Close resolves builders, refuses new work, drains binding roots,
and releases the final artifact when its last lease ends.

The one-VM packet accounts for compile requests, builds, joins, artifacts,
mapping intervals, committed pages, reservation, metadata, bindings, and every
lease. The two-VM packet uses identical source and canonical artifact identity
but distinct store and mapping provenance, and proves that close or purge in
one VM cannot affect the other. No process-global registry or lookup appears
in either path.

### P4: generation and publication

P4 reuses the shadow's route and lease matrix against production owners. It
adds the complete scheduler transaction as the only
`CommittedGenerationSeal` mint and one late non-cloneable `BindingOpen` for
each current, old, dynamic, retained, and host publication route. Stale,
duplicate, purging, retired, foreign-table, wrong-VM, wrong-product, and
runtime-fingerprint mismatches consume or abandon the open without partial
publication.

The bridge stays until loader, external fun, host apply, spawn, explicit code
operations, low-level VM and host loading, dynamic JIT, retained static
discovery, reload, late compilation, tracing, deoptimization, soft and hard
purge, and shutdown all use the transaction or cannot publish. Linked static
text needs its own independently owned backing; a raw process-image entry
cannot satisfy P1 or P2.

### Fresh unsafe evidence

The replacement cannot inherit ADR 0024's default-on measurements. Its ADR
0009 packet reruns a named real compute workload against the feature-off safe
interpreter and requires the standing improvement threshold, while a matched
replacement-versus-legacy run reports compilation, instructions, latency,
reserved mappings, committed pages, and cross-scheduler duplicate work. It
also includes safe-versus-native semantic and pinned-OTP differentials, the
default-off feature matrix, sanitizer or equivalent coverage, and the OS
reclaim proof.

No Cargo feature, implementation, production admission, or default change is
claimed until that packet and a later activation decision land.

## Production promotion gates

Production work may begin only when all of these gates are met:

1. Every emitted definition supplies a canonical VM-neutral direct-dependency
   closure. Ineligible artifacts remain per-binding and never weaken identity.
2. The custom per-artifact provider completes the sole-owner handoff and real
   OS reclaim proof, with exact committed-page, reservation, mapping,
   descriptor, source-map, relocation, and unwind accounting. The current
   arena and linked process-image text are not relabeled as independently
   reclaimable.
3. A retaining binding lease replaces the raw Copy handle as the provenance on
   every native entry, local inheritance, external and dynamic dispatch,
   resume, deoptimization, error, yield, and typed-exit path.
4. RA-6 exact statepoints, roots, subsites, and exact-generation references
   join the real purge proof. A counter snapshot cannot substitute for these
   authorities.
5. Reload, old-code, soft purge, hard purge, tracing, deoptimization, shutdown,
   late compile, and two-VM collision tests pass against real production
   owners and the pinned OTP oracle.
6. The one-VM path remains one VM-local current lookup and one outer activation
   lease. Native local calls retain zero per-call reference-count or fleet-wide
   coordination work.
7. Store caps and shutdown behavior remain deterministic under real compiler
   failure, cancellation, and memory pressure.
8. A compact stopped-token tournament passes the 10,000, 100,000, and
   1,000,000 suspended-process density gate without adding a universal process
   field or weakening exact lifetime authority.
9. The selected bounded VM-local store receives contention and memory evidence
   in a real shared `Environment`. The shadow host store, one-VM mutex, and
   per-token `Arc` shape remain protocol evidence only.

## Replacement and shadow deletion gates

Once the production protocol satisfies the promotion gates, it should replace
and delete these implicit lifetime mechanisms where they cease to have another
consumer:

- raw `NativeCodeHandle` as the sole entry provenance;
- the raw-address registry as a lifetime authority;
- `JitCache.retired` as a binding graveyard; and
- per-hook duplicate text caches after the shared text owner fully replaces
  them.

Delete the shadow feature, example, tests, and this experiment packet only
after production exposes equivalent transition, compile, memory, and lease
counters and the focused production tests cover the same matrix. Until then,
the shadow is evidence for protocol selection, not an alternate runtime.

## Reproduce

```console
cargo run -p dreamvm-jit-cranelift \
  --features code-lifetime-tournament \
  --example code_lifetime_tournament_packet
cargo test -p dreamvm-jit-cranelift \
  --features code-lifetime-tournament \
  --test code_lifetime_tournament
cargo test -p dreamvm-jit-cranelift \
  --features code-lifetime-tournament-loom \
  --test loom_code_lifetime_tournament
```
