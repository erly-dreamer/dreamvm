# Runtime architecture continuation

## Entry condition

This plan is closed to implementation until the exact **core structural
convergence** gate in the
[runtime architecture ceiling-removal plan](runtime-architecture-ceiling-removal.md)
has passed at one integrated revision. In particular, a copyable no-drop
execution word, Fragment detachment, one resident authority, exact native
statepoints, process-owned re-entry, and VM-local scheduler-shared code
lifetime must already be production contracts.

Research, fixtures, and read-only inventories may be prepared earlier when
they do not preserve a bridge or compete with a core kernel owner. Any finding
that exposes a missing core authority, incomplete bridge deletion, or failed
checkpoint proof returns to the core plan. It cannot be relabeled as
continuation work.

This is a pickup-ready continuation ledger, not a loose backlog. Each entry
names its representation change, authority flow, schemas, oracle, measurement
packet, first consumer, bridge deletion, stop conditions, ownership, evidence,
and reprioritization trigger. Detailed state machines and experimental results
belong in their owning design and performance documents.

## Scheduling rule

After the entry gate, select work from current
[performance status](../perf/status.md) and the
[OTP performance gap plan](otp-performance-gap-closure.md). Prefer the entry
that removes the largest measured fixed-work, memory, or code-quality owner.
First record the quiet-host baseline for the converged runtime and update that
frontier. Counter packets are the loaded-host iteration loop after that point;
later baselines wait until retained improvements make another comparison
useful.

Only one worker edits a term representation, heap and fragment policy,
resident and placement kernel, registry identity, text store, or native
emitter at a time. The integrating maintainer owns schema changes, OTP
adjudication, cross-entry ordering, and bridge deletion.

## Remaining term families

- **Current and target representation:** At the entry gate, lists and tuples
  use flat heap or fragment words. Every deferred family is reached from the
  same copyable execution word through an exact family-specific heap or
  manifest descriptor. Migrate floats and bignums to inline headered objects,
  identities to immediates or fixed headers, funs and native records to
  declared term-slot shells, and binaries, resources, magic payloads, and
  match contexts to shallow descriptors with explicit external leases.
- **Authorities consumed and produced:** Consume `ExecutionWord`, `RegionSet`,
  `RootInventory`, Fragment manifests, `VmTermContext`, and exact external
  leases. Produce one scanner and one owner law per migrated family without
  changing the public `OwnedTerm` and borrowed-handle boundary.
- **Dependencies and schemas:** The term-word, header, root, manifest, identity
  provenance, and statepoint schema versions must already be authoritative.
  A family that can reach generated code also needs arbitrary-input native
  admission for its new header kind.
- **Oracle:** Compare constructors, projection, equality, order, hash, format,
  ETF, exceptions, and lifetime behavior with the independent interpreter and
  pinned OTP. Keep canonical identity in `erly-symbols`.
- **Counter and density packet:** Record family allocations, live and copied
  words, descriptor and manifest entries, external lease operations, clone and
  drop actions, collection visits, retained bytes, pause tails, and process
  density at 10K, 100K, and safe increasing counts.
- **First consumer:** Start with the highest dynamically attributed deferred
  family in the active OTP gap rows. If attribution is tied or absent, use the
  float and bignum pair because it closes inline scalar and variable-sized
  payload layouts before external-lifetime families.
- **Bridge and deletion gate:** Delete that family's legacy owner descriptor,
  clone, drop, trace, detach, ledger, and conversion arms in the same series.
  The entry closes when no deferred family owner remains and the old owning
  `Term` implementation can be removed entirely from runtime internals.
- **Stop or reopen conditions:** Stop if the header cannot expose every mutable
  term slot, an identity shortcut forks semantic identity, a shared interior
  can retain a process pointer, or a family adds common-path owner lookup or
  reference counting. Reopen family order when dynamic attribution changes.
- **Owning code and evidence:** `dreamvm-term`, `dreamvm-gc`, interpreter,
  mailbox, distribution, code loading, native boundary, and family BIF crates;
  their real fixture, property, differential, forced-GC, and manifest tests;
  ADRs 0004, 0013, 0028, and 0040; the term migration design and crate scopes.
- **Evidence status and reprioritization:** List and tuple production evidence
  is an entry prerequisite. Other-family evidence is not yet production
  complete. Promote a family immediately when it dominates a Red or 10x row,
  blocks broader native admission, or creates disproportionate retained
  memory.

## Heap and fragment policy

- **Current and target representation:** The core gate supplies one safe
  compacting generational heap, heap-copy-only mailbox ingress, and one
  canonical exact Fragment authority with complete lifecycle, root-offset, and
  manifest contracts. It does not open attachment or select chunking, segment,
  growth, or unsafe collector policy. Compare exact-size and chunked
  construction, segment-relative layout and adoption, seal-time swizzling,
  fragment integration, tiny inline messages, block growth, promotion, major
  cadence, remembered sets, shrink, and allocator classes without multiplying
  word formats or ownership authorities. An unsafe peer is not scheduled by
  default.
- **Authorities consumed and produced:** Consume `RegionSet`, `RunLease`,
  `RootInventory`, Fragment state, manifests, and external leases. Produce
  measured allocation, collection, adoption, integration, and retirement
  policies. Shared fragments remain immutable.
- **Dependencies and schemas:** Word, object-header, manifest, root-inventory,
  process-memory, and statepoint schemas are fixed. An optional 5c opening adds
  its attachment schema only with complete trace, quiescence, receiver-exit
  cleanup, retirement, reuse, current-layout, and density proof. Policy changes
  cannot alter public roots or generated root meaning.
- **Oracle:** Policy property and behavior differentials, the independent
  interpreter, pinned OTP for BEAM-visible results and ordering, and manifest
  conservation under forced collection and failure. A fresh unsafe packet also
  compares against the safe production collector.
- **Counter and density packet:** Measure allocated, copied, promoted,
  remembered, scanned, adopted, integrated, retained, reserved, peak,
  simultaneous-space, post-shrink, and external bytes. Report pause
  distributions, escaped-subterm retention, mailbox slope, and 10K, 100K, and
  safe-capacity process rows.
- **First consumer:** Use the highest-volume message or allocation shape from
  the active process/message, socket-list, binary-parsing, and Phoenix rows.
  Keep heap copy as the control. Open optional 5c only when retained-copy work
  is a measured owner, before adding segment adoption or integration
  complexity.
- **Bridge and deletion gate:** Delete superseded growth tables, duplicate
  snapshot vectors, unused remembered-set forms, and unused fragment
  construction or integration arms when a policy wins. If 5c opens, its
  heap-or-attached schema and complete lifecycle land atomically. The safe
  identical-word backend remains an intentional oracle, not a bridge.
- **Stop or reopen conditions:** Stop on pause-tail or process-density
  regression, mutable shared fragments, hidden whole-graph scans, or policy
  state added per process without a measured consumer. Reopen a rejected
  policy only when workload shape or allocator evidence changes.
- **Owning code and evidence:** `dreamvm-gc`, `dreamvm-term`, `dreamvm-mailbox`,
  process and scheduler integration, native root adapters; collector,
  fragment, density, and real protocol tests; ADRs 0009, 0013, and 0028; term
  migration, authority protocol, and performance documents.
- **Evidence status and reprioritization:** Core convergence supplies the
  canonical authority and heap-copy control. Attachment, construction,
  integration, segment, adoption, unsafe collector, and heap policy evidence
  remains workload-dependent. Reprioritize when collection or fragment
  counters become a leading owner, pause tails violate fairness, or density
  blocks process scaling. Open an unsafe collector tournament only when
  attributed safe-collector cost is a leading owner and a fresh ADR 0009 packet
  names the decision, threshold, budget, and stop condition.

## Broader native coverage

- **Current and target representation:** The entry gate admits one complete
  `gen_server` semantic vertical. Expand direct execution definition by
  definition from source-attributed dynamic statepoint and fallback evidence,
  leaving cold or slow-dense code in the interpreter.
- **Authorities consumed and produced:** Consume canonical compiler execution
  IR, `StatepointDescriptor`, `ExecutionState`, `RunLease`, exact roots,
  fragments, `CodeBinding`, typed effects, and source attribution. Produce
  per-definition admission certificates and exact diagnostics.
- **Dependencies and schemas:** Term, root, helper, effect, exception,
  statepoint, private ABI, binding, and source-map schema versions must match at
  entry. New opcode support cannot add an ad hoc side-exit protocol.
- **Oracle:** Execute the same real `.beam` fixture through the independent
  interpreter, generated path, and pinned OTP. Compare result, exception,
  logical state, mailbox and signal effects, reductions, yield points, code
  generation, and reload behavior.
- **Counter and density packet:** Record dynamic admissions, rejection owners,
  statepoint hits, published and reloaded words, helpers, typed exits, spills,
  effects, reductions, polls, compile cost, code and metadata bytes, and
  complete-row instructions and cycles when ready.
- **First consumer:** Select the hottest source-attributed fallback region in
  the highest-priority OTP gap row whose required term and helper families are
  already exact. Prefer a closed real application transaction over an opcode
  count milestone.
- **Bridge and deletion gate:** Delete the admitted definition's old bespoke
  continuation, status, replay, helper, and fallback-only branches once its
  complete matrix passes. Interpreter execution remains a deliberate tier and
  oracle, not a bridge to delete.
- **Stop or reopen conditions:** Stop when direct work does not increase,
  statepoint or helper work absorbs the gain, metadata grows without a dynamic
  consumer, fairness changes, or compiler and interpreter share the authority
  being tested. Reopen on new profile attribution or a removed prerequisite.
- **Owning code and evidence:** `dreamvm-ir`, `dreamvm-native-statepoint`,
  `dreamvm-jit-cranelift`, interpreter, scheduler, process, native helpers, and
  source inspection; real fixture, descriptor mutation, differential, failure,
  reload, and density tests; ADRs 0010, 0017, 0024, 0031, 0032, and 0038.
- **Evidence status and reprioritization:** Only the core vertical is admitted
  at entry. Reprioritize coverage when dynamic fallback frequency, helper
  fixed work, or an order-of-magnitude application row identifies a stronger
  closed region.

## Running bank and compact-spill policy

- **Current and target representation:** The core gate supplies one
  scheduler-local logical register bank under `RunLease`, one exact activation
  spill while code runs, and one compact process-owned spill when an activation
  stops. Compare bank extent and growth, activation-spill inline capacity and
  size classes, dense versus sparse stopped encoding, and scheduler-local
  pooling with remote return versus a synchronized shared pool. No candidate
  may restore a permanent full register bank to every process.
- **Authorities consumed and produced:** Consume `ExecutionWord`, `RunLease`,
  `StatepointDescriptor`, `ExecutionState`, `RootInventory`, and the
  process-owned suspended-state contract. Produce only allocation, pooling,
  encoding, reuse, and remote-return policy. The descriptor remains the live
  extent and root authority.
- **Dependencies and schemas:** Term-word, logical-register, root-location,
  descriptor, spill, resident-owner, run-lease, migration, and stopped-state
  schemas are fixed. A pooled allocation cannot outlive or change the identity
  of its activation owner.
- **Oracle:** Run the same real call, recursion, exception, forced-moving-GC,
  yield, suspension, migration, takeover, and re-entry fixtures through the
  independent interpreter and each layout. Poison every unlisted bank and spill
  slot, rewrite every root, and compare complete reconstructed state with pinned
  OTP where behavior is visible.
- **Counter and density packet:** Measure bank extent, growth, committed and
  reserved bytes, spill live and capacity words, inline hits, dense and sparse
  bytes, size-class slack, pool hits, local and remote returns, allocation work,
  cache evidence, and stopped-state density at 10K, 100K, and safe increasing
  counts.
- **First consumer:** Use the core `gen_server` vertical's observed running and
  stopped spill distribution. Establish the simple exact bank and unpooled
  spill as the control, then test scheduler-local reuse before any shared pool.
- **Bridge and deletion gate:** Delete permanent process X widening,
  thread-local scratch capacity, duplicate frame-status storage, losing spill
  encodings, and losing pools when the selected policy passes. Retain no second
  writable spill or conversion cache.
- **Stop or reopen conditions:** Stop on a fixed per-process native floor,
  hidden root extent, shared hot-path lock, unbounded slack, remote-return race,
  scheduler pointer in stopped state, or process-density regression. Reopen
  only when the observed bank or spill distribution changes materially.
- **Owning code and evidence:** `dreamvm-native-statepoint`, JIT, scheduler,
  process, term and GC owners; register-storage, statepoint, migration, failure,
  density, and application packets; ADRs 0014, 0024, and 0033 plus the native
  statepoint design. The scheduler-local bank is selected architecture, while
  its extent, spill encoding, pooling, and remote return remain unselected.

## GC-only stack-map hybrid policy

- **Current and target representation:** The core gate uses descriptor-verified
  explicit publication at every admitted statepoint. Compare replacing those
  physical root stores only at proven GC-only calls whose generated frame stays
  active with finalized Cranelift user stack maps. Suspension, migration,
  effectful exits, takeover, re-entry, and non-root materialization remain
  explicitly process-owned.
- **Authorities consumed and produced:** Consume the logical
  `StatepointDescriptor`, exact `CodeBinding`, finalized return-address map,
  runtime stack-discovery ABI, `RootInventory`, and moving collector. Produce a
  site-local physical root-location choice, never a second logical descriptor
  or reconstruction authority.
- **Dependencies and schemas:** Descriptor, root-location, native ABI, unwind,
  target, backend-version, binding, source-map, and artifact schemas are fixed.
  Admission cross-checks every finalized stack-map entry against the descriptor
  and revalidates the pinned Cranelift behavior after a backend bump.
- **Oracle:** Differentially execute the explicit-publication and hybrid forms,
  force collection at every eligible call, make each mapped slot the sole root
  of a distinct object, rewrite it, poison unlisted slots, and verify reload and
  complete logical state against the interpreter and pinned OTP.
- **Counter and density packet:** Record eligible and selected sites, explicit
  publication and reload words removed, backend spill and reload operations,
  stack-map entries and bytes, extra statepoints, stack-discovery work, code and
  metadata bytes, compile latency, dynamic hits, instructions, cycles, and
  pause tails on every supported target.
- **First consumer:** Select the hottest core-vertical statepoint that is a
  transient collecting call with no suspension, migration, effect commit,
  takeover, re-entry, or interpreter exit. Keep the explicit form as the
  same-build control.
- **Bridge and deletion gate:** For an admitted hybrid site, delete its duplicate
  explicit root stores and duplicate root registration while retaining the
  descriptor and process-owned exit data. If the candidate loses, delete its
  stack-map retention, stack walker, and admission branch completely.
- **Stop or reopen conditions:** Stop when logical roots cannot be matched
  exactly after lowering, the active frame or binding is ambiguous, a platform
  lacks a proven stack-discovery ABI, unwind or panic can invalidate the map,
  metadata or spill work absorbs the gain, or any non-GC lifetime depends on a
  machine frame. Reopen after backend or profile evidence changes.
- **Owning code and evidence:** `dreamvm-native-statepoint`,
  `dreamvm-jit-cranelift`, native code, collector and binding owners; lowering,
  map-mutation, forced-GC, target, panic, differential, and application tests;
  ADRs 0024 and 0038 plus pinned Cranelift source and the native statepoint
  design. Backend support is proven, but no production hybrid is selected.

## Interrupt publication and poll policy

- **Current and target representation:** The core gate supplies monotonic typed
  interrupt observation in each descriptor and exit. Compare one atomic reason
  and epoch publication word with scheduler-local cached observation plus
  remote publication flags, and tune poll placement and interval within the
  verifier-proven fairness bound. A remote request never mutates an unpublished
  register bank.
- **Authorities consumed and produced:** Consume process and scheduler interrupt
  ownership, `RunLease`, `StatepointDescriptor`, reduction ledger, resident and
  route generations, and takeover and exit protocols. Produce only publication,
  cache, ordering, coalescing, and poll-cadence policy; typed reason and resume
  semantics remain unchanged.
- **Dependencies and schemas:** Interrupt-reason, request-epoch, descriptor,
  reduction, memory-ordering, resident-generation, migration, tracing, code
  epoch, and exit-record schemas are fixed. Every generated loop has a verified
  maximum work bound between observations.
- **Oracle:** Compare interpreter and generated behavior for yield, migration,
  code change, debugger and tracing takeover, process exit, and simultaneous
  reasons. Deterministic and Loom tests cover request versus poll, commit,
  migration, close, stale epoch, and owner change; pinned OTP protects visible
  ordering and progress.
- **Counter and density packet:** Measure requests, publications, coalesces,
  local cache hits and misses, remote flags, atomic reads and writes, polls,
  reasons observed, stale rejects, maximum work and time between polls,
  takeover latency, cache-line traffic, fairness, and scheduler and process
  fixed bytes.
- **First consumer:** Use the core vertical's longest admitted native loop plus
  tracing takeover and process-exit races. Establish the direct atomic
  publication word as the control before testing a scheduler-local cache.
- **Bridge and deletion gate:** Delete thread-local deopt and bail signals,
  duplicate frame status, losing interrupt words or caches, and obsolete poll
  branches after selection. One request authority and one observed exit record
  remain.
- **Stop or reopen conditions:** Stop on a lost or misclassified reason, stale
  cache after migration, ambiguous priority or epoch, unbounded poll interval,
  shared cache-line regression, fairness change, or takeover latency above the
  measured bound. Reopen when dynamic reason mix, loop shape, or scheduler
  topology changes materially.
- **Owning code and evidence:** Native statepoint, JIT, scheduler, process,
  tracing, code and resident owners; interrupt, reduction, effect, migration,
  takeover, Loom, latency, and application packets; ADRs 0014 and 0030 plus the
  native statepoint and scheduler migration designs. Monotonic observation is
  selected architecture; physical publication, caching, and cadence remain
  unselected.

## Execution engine and native call tournaments

- **Current and target representation:** The core gate proves semantic frame,
  nested call, tail call, and re-entry ownership using the current explicit
  publication path. Compare a full Cranelift baseline CFG, threaded or
  superinstruction interpreter plus optimizing JIT, and template baseline;
  separately compare bounded machine-stack calls, flat continuation dispatch,
  and a hybrid physical convention.
- **Authorities consumed and produced:** Consume backend-neutral execution IR,
  statepoint and effect schemas, process-owned continuations, `RunLease`, and
  exact bindings. Produce replaceable engine adapters and a selected physical
  call ABI without changing semantic continuation ownership.
- **Dependencies and schemas:** The private ABI, descriptor, source map,
  binding, unwind, exception, and re-entry schemas are fixed. Engine adapters
  must consume the same admission certificate and inspection artifacts.
- **Oracle:** Use the interpreter and pinned OTP on call depth, recursion,
  tail-call cycles, exception, GC, tracing, reload, deopt, yield, and migration
  fixtures. Cross-engine differential tests compare complete logical state.
- **Counter and density packet:** Measure dispatches, direct work, physical
  calls, continuation operations, spills, statepoints, helper calls,
  instructions, branches, code bytes, compile latency, stack depth, suspended
  bytes, and one-process through density-scale memory.
- **First consumer:** Run the semantic call fixture unchanged through the first
  alternate adapter, then test the highest attributed function-call owner in
  the active application rows. Do not start with a synthetic engine-only loop.
- **Bridge and deletion gate:** Keep at most one bounded tournament adapter per
  candidate. Delete losing adapters, ABI shims, duplicate dispatch tables, and
  obsolete scratch or frame layouts when the winner is selected.
- **Stop or reopen conditions:** Stop when an engine weakens exact exits,
  duplicates semantic IR, taxes the one-VM path, retains machine stacks across
  suspension, or wins a microbenchmark while losing integrated direct work.
  Reopen after backend, profile, or workload evidence materially changes.
- **Owning code and evidence:** Interpreter, `dreamvm-ir`,
  `dreamvm-native-statepoint`, `dreamvm-jit-cranelift`, native code and
  scheduler crates; call, tail-call, recursion, exception, migration, oracle,
  and application benchmarks; ADRs 0010, 0017, 0024, 0032, and 0038.
- **Evidence status and reprioritization:** The semantic architecture is an
  entry prerequisite; physical selection remains open. Reprioritize when
  dispatch, helper, call, or compile counters become the leading native owner.

## AOT and JIT expansion

- **Current and target representation:** AOT remains a private deterministic
  inspection surface and JIT a dynamic producer of the same execution IR,
  statepoint schema, source attribution, and binding provenance. Expand shared
  lowering, type and shape facts, specialization, deoptimization, and profile
  feedback without requiring identical code bytes between producers.
- **Authorities consumed and produced:** Consume validated compiler facts,
  type provenance, statepoints, helper effects, `TextArtifact`, `CodeBinding`,
  and independent interpreter semantics. Produce shared optimizations,
  producer-specific objects, and comparable generated-code diagnostics.
- **Dependencies and schemas:** Execution IR, type-fact, deopt, source-map,
  artifact identity, binding, helper ABI, and target-feature schemas are
  versioned. Static and dynamic producers must identify equivalent logical
  definitions and different physical context honestly.
- **Oracle:** Compare AOT, JIT, interpreter, and pinned OTP results and logical
  exits. Inspect generated chunks by BEAM source definition and attribute
  profiles back to the shared IR decision that produced them.
- **Counter and density packet:** Record compile and link cost, text and
  metadata bytes, statepoints, spills, helpers, deopts, specialization guards,
  code reuse, instructions, cycles, branch and cache evidence, readiness, and
  process and VM memory.
- **First consumer:** Take the hottest retained definition whose AOT and live
  JIT captures already match logically, identify one structural code-quality
  owner, and run a complete profile-attributed optimization loop.
- **Bridge and deletion gate:** Delete producer-specific lowering and metadata
  variants once the shared schema expresses them. Delete rejected
  specializations and their guards rather than accumulating dormant modes.
- **Stop or reopen conditions:** Stop when an optimization makes deopt or
  statepoint cost dominant, relies on unsound type certainty, harms code size
  or compile latency disproportionately, or improves only generated assembly
  aesthetics. Reopen from measured source attribution.
- **Owning code and evidence:** `dreamvm-ir`, AOT tooling, native statepoint,
  JIT, code binding, generated-code inspection, and application fixtures;
  AOT/JIT comparison, deopt, profile, differential, and code-size tests; ADRs
  0017, 0024, 0032, and 0038 plus the AOT and compiler designs.
- **Evidence status and reprioritization:** Shared inspection infrastructure
  and one rejected optimization loop already provide research evidence. Broad
  production optimization waits for core convergence. Promote the entry when
  native code quality, not VM ownership or helper work, dominates a top gap.

## Host-wide text sharing and eviction

- **Current and target representation:** The entry gate provides bounded
  non-evicting VM-local text shared by schedulers and exact VM-local bindings.
  Compare a host-wide immutable text store, shared baseline plus VM-specialized
  optimized text, and VM-local text; add eviction only after independent text
  reclaim and lease quiescence are real.
- **Authorities consumed and produced:** Consume canonical VM-neutral artifact
  identity, independently owned text, target compatibility, and VM-local
  `CodeBinding`. Produce a host store lease and deterministic admission,
  bypass, reclaim, and shutdown policies. VM semantic state stays local.
- **Dependencies and schemas:** Artifact key, dependency closure, target
  feature, ABI, statepoint, source-map, binding, and store-accounting schemas
  must match. No host key includes a VM-local pointer or generation.
- **Oracle:** Two and many VMs with equal and colliding module names must retain
  independent literals, imports, reload, purge, tracing, and shutdown behavior
  under the interpreter and pinned OTP.
- **Counter and density packet:** Measure store lookups, joins, compiles,
  bypasses, leases, reclaim, contention, committed and reserved text,
  metadata, duplicate bytes removed, one-VM latency, many-VM PSS, stopped-token
  density at 10K, 100K, and 1M, and eviction tail latency.
- **First consumer:** Share one VM-neutral baseline artifact across two VMs
  while retaining separate bindings. Add one bounded eviction scenario only
  after last-lease reclaim succeeds with real backend pages.
- **Bridge and deletion gate:** Delete VM-local duplicate text for artifacts
  admitted to the host store, duplicate compiler singleflight, and any
  temporary host-to-VM key adapter. Keep VM-local bindings permanently.
- **Stop or reopen conditions:** Stop on a one-VM coordination tax, per-call
  reference counting, host lock on local calls, ambiguous artifact identity,
  nondeterministic memory-pressure behavior, or fleet semantics leaking into
  BEAM code. Reopen when multi-VM duplication is measured material.
- **Owning code and evidence:** JIT backend, native code, code server, host
  runtime, AOT loader, scheduler, and binding scopes; lifetime, reload, purge,
  shutdown, collision, density, contention, and application tests; ADRs 0024,
  0034, and 0038 plus the code-lifetime packet.
- **Evidence status and reprioritization:** The protocol has shadow evidence;
  host sharing and eviction are not production-selected. Promote only when
  text duplication across simultaneous VMs is material after VM-local sharing.

## Maps and selective mailboxes

- **Current and target representation:** Compare heap flat maps, owner-local
  heap HAMTs, fragment-owned immutable nodes, external non-owning maps, and
  transient builders on real key distributions. Keep the contiguous common
  mailbox and compare contiguous chunks or upgrade-on-demand stable indexing
  for long selective mailboxes.
- **Authorities consumed and produced:** Consume `ExecutionWord`, process heap,
  Fragment, manifests, semantic term order and hash, mailbox ordering, and
  `RunLease`. Produce one map ownership layout and one mailbox upgrade policy
  without shared interiors that hide process pointers.
- **Dependencies and schemas:** Term-family migration for map keys and values,
  object headers, collector slots, fragment offsets, identity semantics,
  selective-receive ordering, and statepoint projection must be exact.
- **Oracle:** Pinned OTP differentials cover map equality, ordering, hashing,
  updates, exceptions, ETF, receive ordering, save-pointer behavior, signals,
  priority, timeout, and escaped message subterms. The interpreter remains the
  internal oracle.
- **Counter and density packet:** Record map size and shape distributions,
  probes, compares, hashes, allocations, copied words, fragment retention,
  receive scans, upgrades, skips, removals, mailbox bytes, cache evidence,
  pause tails, and process density.
- **First consumer:** Choose the map or selective-receive shape with the
  greatest dynamic ownership in an active OTP gap. Preserve the current flat
  common case while testing one upgrade threshold against a real protocol.
- **Bridge and deletion gate:** Delete shared legacy HAMT graph ownership,
  recursive detach arms, losing map nodes, and losing mailbox index forms.
  Downgrade or retirement must reclaim auxiliary mailbox state exactly.
- **Stop or reopen conditions:** Stop when a map needs a universal table lookup
  or shared refcount, a mailbox taxes short FIFO receives, semantics depend on
  hash iteration order, or escaped subterms retain unbounded dead backing.
  Reopen when distributions or selective-scan attribution change.
- **Owning code and evidence:** Term and GC, map BIF, mailbox, process,
  interpreter, ETF and distribution, JIT projection; real map and protocol
  fixtures, OTP differentials, property and density tests; ADRs 0004, 0013,
  0031, and 0040 plus mailbox and term designs.
- **Evidence status and reprioritization:** Candidate layouts remain
  unselected. Promote when map or selective-mailbox work is a top measured
  owner after common term and statepoint convergence.

## Compact registries

- **Current and target representation:** Current monitor, alias, timer,
  reference, port, and related registries use general Rust containers and
  comparatively wide identity keys. Move only proven VM-local routing indexes
  to compact local keys and dense or segmented storage while preserving full
  canonical identity at semantic and external boundaries.
- **Authorities consumed and produced:** Consume canonical `erly-symbols`
  identity, VM domain, generation and non-wrap rules, lifecycle ownership, and
  exact external provenance. Produce compact local lookup keys that authorize
  routing but never equality or hashing.
- **Dependencies and schemas:** Identity provenance, PID directory lifecycle,
  route generation, ETF, distribution, monitor and alias semantics, timer
  cancellation, and VM isolation schemas must be stable.
- **Oracle:** Pinned OTP differentials cover create, compare, hash, order,
  encode, remote round trip, cancellation, exit races, stale key rejection,
  reuse, and exhaustion. Cross-VM property tests reject provenance confusion.
- **Counter and density packet:** Measure key bytes, entries, allocations,
  lookups, hashes, probes, cache lines, tombstones, reuse, stale rejects,
  per-process metadata, and 10K, 100K, and safe-capacity linked, monitored,
  timer, and alias shapes.
- **First consumer:** Compact the single registry with the largest measured
  per-process byte slope or lookup instruction owner. Start with a local index
  adapter whose canonical boundary remains unchanged.
- **Bridge and deletion gate:** Delete the old wide-key container and adapter
  after all producers and consumers use the compact index. Never retain two
  writable registries or a bidirectional synchronization layer.
- **Stop or reopen conditions:** Stop if compact keys enter semantic equality,
  wrap or reuse ambiguously, require a global lookup on a local hot path, or
  increase empty-process metadata. Reopen from registry-specific density and
  cache evidence.
- **Owning code and evidence:** `erly-symbols` only for canonical identity,
  DREAM process, scheduler, resources, timer, signal, distribution, term, and
  host runtime for local indexes; lifecycle, differential, Loom, exhaustion,
  and density tests; ADRs 0004, 0015, 0022, and 0040 plus crate scopes.
- **Evidence status and reprioritization:** No compact registry is selected by
  this plan. Promote when exact memory decomposition or lookup attribution
  identifies a registry as a leading owner.

## Placement, balancing, and NUMA policy

- **Current and target representation:** Core convergence supplies owner-grant
  transfer, one simple bounded resident-arena growth rule, exact locality
  counters, and a safe no-migration fallback. Compare arena growth, pull, push,
  fresh-child placement, recent-IPC pinning, same-NUMA preference, evacuation,
  and no-migration policies without changing resident authority.
- **Authorities consumed and produced:** Consume `DemandCell`, owner grants,
  route and resident generations, scheduler topology, `RunLease` quiescence,
  ingress ordering, and locality observations. Produce policy decisions only;
  policy never owns or pops a resident.
- **Dependencies and schemas:** Scheduler topology, demand, transfer,
  generation, counter, readiness, and process-conservation schemas are fixed.
  Host topology is an input, not a semantic identity.
- **Oracle:** Pinned OTP and interpreter comparisons protect message, signal,
  priority, reductions, and progress semantics. Deterministic and Loom tests
  cover stale demand, simultaneous destinations, offline, close, and recovery.
- **Counter and density packet:** Measure offers, grants, declines, transfers,
  retries, wakes, queue operations, remote first touches, cache and NUMA
  evidence, runnable latency, throughput, fairness, migration bytes, and
  scheduler and process fixed memory.
- **First consumer:** Test the active Phoenix saturation counterfactual and one
  compute-fanout control through the same owner-grant substrate. Retain
  no-migration as the safety and attribution control.
- **Bridge and deletion gate:** Delete losing policy branches and current
  placement hints that duplicate route authority. Keep only observations used
  by the selected policy and one explicit safe fallback.
- **Stop or reopen conditions:** Stop if policy can steal without an owner
  grant, needs a shared resident lock, loses work, changes fairness, mistakes
  endpoint loss for process death, or makes NUMA assumptions without topology
  evidence. Reopen after workload or host topology changes.
- **Owning code and evidence:** Scheduler, resources, process directory, host
  runtime, topology and counter harnesses; owner-grant, migration, wake,
  Phoenix, compute-fanout, Loom, and density tests; ADRs 0014 and 0022 plus the
  scheduler migration design.
- **Evidence status and reprioritization:** Owner-grant authority is a core
  prerequisite, but policy selection remains open. Promote when scheduler
  imbalance or remote first-touch work is a top attributed owner.

## Many-VM fleet mode

- **Current and target representation:** The common case remains one or two
  independently owned VMs. Compare dedicated, lazy, parked, host-budgeted, and
  scheduler-context lease policies for many mostly idle VMs without changing
  VM-local term, identity, binding, resident, or ingress authority.
- **Authorities consumed and produced:** Consume VM lifecycle, scheduler
  topology, host runtime budget, `ArrivalCell`, VM-local bindings, and exact
  shutdown quiescence. Produce host scheduling leases and admission policy,
  never shared semantic state.
- **Dependencies and schemas:** VM domain, shutdown, text-sharing, scheduler
  lease, ingress, timer, distribution, readiness, and memory-accounting schemas
  must be stable. Host-wide text is optional, not a hidden prerequisite.
- **Oracle:** Run one, two, and many isolated VMs with colliding module names,
  identities, ports, timers, distribution, reload, and shutdown. Compare each
  VM's BEAM-visible behavior with pinned OTP.
- **Counter and density packet:** Report VM, scheduler, thread stack, runtime,
  timer, directory, text, binding, resident, allocator, PSS, wake, park,
  readiness, shutdown, and marginal process costs. Separate fixed host cost
  from per-VM slope.
- **First consumer:** Start with many idle VMs and a small active subset under
  an explicit host budget, while one-VM and two-VM controls run the same work.
- **Bridge and deletion gate:** Delete duplicate dormant runtime owners and
  losing fleet modes after selection. Do not leave a per-operation policy
  branch in the one-VM path.
- **Stop or reopen conditions:** Stop if fleet mode adds common-path atomics,
  leaks VM identity, couples failure domains, delays required wakeups, or
  worsens one-VM behavior materially. Reopen when a real multi-VM deployment
  or measured idle fleet cost exists.
- **Owning code and evidence:** Host runtime, VM lifecycle, scheduler,
  directory, timers, distribution, native code, and CLI assembly; isolation,
  readiness, shutdown, stress, memory, and differential tests; ADRs 0014,
  0015, 0022, 0034, and 0038 plus architecture and host scopes.
- **Evidence status and reprioritization:** Multi-VM correctness exists in
  bounded areas, but fleet policy is not selected. Keep this behind the common
  one-VM and two-VM frontier unless measured deployment evidence promotes it.

## Erly extraction

- **Current and target representation:** Core structural policy remains in
  DREAM while canonical foundation identities remain in erly. Extract a
  proven generic data surface only when it gives erly a coherent direct API
  and has a second real consumer; keep VM policy and DREAM-only layout local.
- **Authorities consumed and produced:** Consume a production-proven DREAM
  contract, erly layer rules, canonical identity ownership, and a concrete
  second consumer. Produce a general erly primitive and a thin DREAM mapping
  with no semantic fork.
- **Dependencies and schemas:** Coordinate both workspaces' layer checks,
  feature matrices, versions, identity provenance, unsafe evidence, and API
  ownership. Pre-1.0 permits direct cleanup rather than compatibility shims.
- **Oracle:** Run erly unit and property tests, DREAM external-consumer builds,
  real `.beam` fixtures, pinned-OTP differentials where semantics apply, and
  cross-workspace type and feature unification checks.
- **Counter and density packet:** Prove the extraction adds no conversion,
  allocation, branch, reference count, lookup, code-size duplication, or
  retained memory on the DREAM hot path. Measure a direct erly consumer too.
- **First consumer:** Extract the smallest production-proven authority-neutral
  primitive requested independently by one erly consumer. Do not begin with a
  DREAM scheduler or VM policy facade.
- **Bridge and deletion gate:** Move the implementation once, update all
  consumers atomically across the owned repositories, and delete the DREAM
  duplicate. No re-export maze, parallel identity, or lasting adapter layer.
- **Stop or reopen conditions:** Stop if the API is useful only to DREAM,
  special-cases BEAM policy, weakens erly usability, adds hot-path remapping, or
  lacks a second consumer. Reopen when another concrete consumer proves the
  shared boundary.
- **Owning code and evidence:** The relevant erly crate and its scope, DREAM
  wrapper and consumers, both workspaces' layer and consumer tests, ADR 0004
  and any new cross-repository ADR, and both repositories' authoritative docs.
- **Evidence status and reprioritization:** Extraction is intentionally
  unselected until production use proves the surface. Promote a candidate when
  duplication causes drift or another erly consumer needs the same neutral
  contract.

## Deferred public AOT and boot optimization

- **Current and target representation:** AOT is a private build-time execution
  and inspection capability. BootImage activation remains rejected by current
  evidence. Reopen public AOT or an AOT-backed boot path only with a complete
  platform, lifecycle, packaging, fallback, observability, and support
  contract plus measured user value.
- **Authorities consumed and produced:** Consume shared AOT/JIT lowering,
  `TextArtifact`, `CodeBinding`, a lease on the code-server-owned exact literal
  owner, loader transactions, reload and purge, generated-project assembly,
  and readiness measurement. Produce a public artifact contract and startup
  selection only if admitted.
- **Dependencies and schemas:** Artifact, target, native ABI, statepoint,
  binding, module-generation, loader, archive, runtime-profile, and fallback
  schemas are versioned and compatible. Dynamic JIT and interpreter fallback
  stay explicit.
- **Oracle:** Generated and ordinary projects run the same real application
  through retained AOT, cold bytecode, dynamic JIT, reload, tracing, failure,
  and pinned-OTP behavior. Packaging tests cover every supported target.
- **Counter and density packet:** Measure build and link time, artifact and
  executable size, first boot and readiness, first request, instructions,
  cycles, faults, RSS and PSS, text reuse, per-VM loading, and one through many
  simultaneous VM startup costs. Separate compilation, loading, binding, and
  execution.
- **First consumer:** Use one representative generated application whose
  current startup decomposition shows native compilation or loading as a
  material owner. Re-run the same-executable boot counterfactual before adding
  a product surface.
- **Bridge and deletion gate:** If admitted, delete private-only assembly
  shims and duplicate AOT/JIT metadata while retaining typed bytecode fallback.
  If rejected, remove the product experiment and keep only the private
  inspection consumer.
- **Stop or reopen conditions:** Stop when startup is not materially improved,
  build or size cost dominates, platform or lifecycle support is incomplete,
  per-VM binding cost remains the owner, or the design reintroduces a separate
  compiler pipeline. Reopen on concrete demand and a changed measurement
  owner.
- **Owning code and evidence:** AOT tooling, JIT, native statepoint, code
  server, CLI, generated projects, host runtime, and boot assembly; product,
  reload, fallback, differential, startup, size, and multi-VM tests; ADR 0038,
  the AOT plan, boot plan, code-lifetime design, and performance status.
- **Evidence status and reprioritization:** The existing private AOT product
  decision and inspection loop are complete against the current runtime. Core
  schema migration must recertify any retained consumer. Public support and
  AOT-backed boot remain deferred. Promote only when measured startup or
  deployment value and a supportable platform contract both exist.

## Portfolio completion

This continuation plan remains self-expanding. A newly attributed structural
owner is added as a focused entry with the same fields before implementation.
An existing entry is reordered when its explicit trigger fires, not because a
worker is available. Superseded candidates and bridges are deleted rather than
kept as historical modes; Git and dated performance packets retain history.

The continuation portfolio is complete only when the active OTP performance
frontier contains no structural owner that these entries claim, every retained
policy has a current consumer and evidence packet, and deferred product work is
either admitted through its gate or remains explicitly closed.
