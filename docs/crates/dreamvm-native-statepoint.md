# dreamvm-native-statepoint

The scalar bit-syntax spike retains unresolved internal context-type, frame-Y
and live-prefix prerequisites in its owned IR and canonical fingerprint. An
empty saved-parent inventory can defer only those command-local prerequisites
to the before-instruction consumer. It makes no internal collector-statepoint
claim. Actual returning local calls still require their exact emitted parent
pushes; non-tail groups and other unresolved outcomes refuse. The interpreter
checks the original context and prepares only Small results without allocation,
or returns before the opcode. This boundary still needs production review.

Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-native-statepoint` owns DREAM's backend-neutral, data-only contract
for native statepoint descriptors and fail-closed descriptor verification. It
turns one exact `dreamvm-ir::CompilerExecutionIr` plus sealed compiler evidence
into an immutable transient certificate. Live JIT and object AOT planning must
consume this same authority rather than derive parallel root, action, effect,
or reconstruction facts.

This crate is safe Rust and sans I/O. It compiles no machine code, publishes no
artifact, binds no VM generation, and executes no process.
The selected
[native execution contract](../design/native/native-execution-contract.md)
defines how a later canonical statepoint identity would join a closed native
product and exact VM-generation binding.
[ADR 0044](../decisions/0044-per-artifact-native-text-ownership.md) selects the
earlier text-mapping, artifact-seal, and VM-local store sequence. Those packets
carry no statepoint certificate and do not open this crate's production path.

## Scope

- Versioned logical statepoint values, storage bounds, canonical locations,
  synchronization inventories, reconstruction requirements, reduction and
  interrupt policy vocabulary, and exact source identities.
- A fail-closed verifier that joins semantic IR with sealed compiler evidence
  and returns no partial certificate.
- A transient certificate that borrows the complete compiler execution IR and
  requires exact semantic equality when rebound.
- Exact owned semantic actions and effects. Exception recipes use verified
  references into the exact action inventory rather than consulting borrowed
  IR or duplicating frame-transfer payloads.
- Exact internal-site structural state and actions only when semantic IR proves
  every prerequisite. Current `bs_match` sites lack match-context type,
  whole-frame Y initialization, and, where applicable, tail-unit or live-X
  initialization authority. Collector safety publishes both conditional
  `catch_end` sites for an exception-capable path only when every restored Y
  slot is safe. A normal-only path publishes neither site, while an unknown Y
  slot retains a typed unresolved proof.
- The bounded deterministic backend-dataflow liveness producer for exact
  whole-instruction logical-register roots.
- Versioned, owned, rejection-only audit-packet vocabulary for carrying that
  producer across the shared live-JIT and object-AOT observation seam.
- Exact structural counters and requested-memory evidence for the schema and
  bounded backend-dataflow producer.

## Shared integer term initialization

The scoped term-control compiler consumes source-bound tuple/map clauses and
the maintained CallExt loop shape. Its plan owns the original
CompilerExecutionIr, not runtime words or a reconstruction certificate. The
existing must-initialized engine supplies operand proofs through the separate
tuple/map and integer admission sets. The term-control transaction extension
uses that engine's bounded register extent for ordinary frames and retains
source-derived receive scan and message-resume backedges. Term-only Trim
admission validates the original open frame and maps each surviving Y
initialization bit from its original pre-transfer slot, clearing the discarded
extent. The existing semantic liveness mapping and canonical interpreter Trim
own root rebasing and physical slot retirement. Integer admission is unchanged.
A backward CallOnly
still requires its exact arity, function entry, frame state and source-atomic
Deallocate/CallOnly pair. Other tail calls remain unpaid before-instruction
escapes; handlers and unrelated backward edges refuse. Function-clause failure
retains original before-instruction deopt. Runtime operation receipts,
paid-phase publication, helper layout and complete consumer qualification
remain required before activating this extension.
The admitted Send retains its ordinary-call source debit; unadmitted tail
calls remain unpaid before-instruction escapes. Each debit already enters the
plan fingerprint and the scoped product key, independently of context ABI.

The actual integer recursion emitter and call-publication planner consume one
sealed, bounded must-initialized producer in this crate. It follows exact
semantic CFG outcome transfers, clears new Y frames despite Allocate's
syntactic definitions, propagates Move and Swap roles, and intersects joins.
The proof owns its exact complete execution IR; source lookup rejects a foreign
member or offset. It grants no liveness exclusion, runtime root loan, native
entry or persistent identity. The independent current-frame join must still
verify actual stores, reloads and the exact paid reduction phase.

## Scoped transaction source planning

The transaction plan owns the original compiler execution IR, exact source
ordinals, frame and initialization facts, typed canonical frontiers including
the original reference guard, and ordered transfer prefixes. Prefix boundaries
and predecessor counts are derived once. Scalar interval proofs retain original
operands, destination,
success action and ordered suffix; the JIT separately qualifies the BIF
operator and canonical runtime cost. Logical X clobber is not permission to
clear physical registers.

A normal-return proof starts at an exact CallReturn action and stops at
exceptional or later-call boundaries. Conditional CatchEnd admission requires
that origin, the original live caught-exception guard and canonical frame
qualification. It does not treat NON_VALUE as an initialized term. Proofs
reuse an exact compiler binding and report their retained heap capacity for
artifact accounting. Transaction encoding has a separate domain; integer and
ABI 3.0 admission and encoding retain their existing contracts.

Real client, server-loop, callback, handler and scalar fixture controls
qualify this source component. The [S4 transaction contract](../design/s4-native-frames-and-links.md#scoped-transaction-implementation)
still requires joined emission, runtime publication, lifetime and ordinary
release qualification. A source plan grants no generated entry or effect
authority.

## Canonical run source planning

The canonical run candidate consumes the same bounded transaction source plan
and its original execution IR, initialization and frame facts. The backend
joins the exact instructions, operands, successors and fixed costs to its own
source commitment and checks initialized term uses before emitting a source.
The completed-function consumer independently checks the emitted control,
helper calls and receipts against those bound facts. Neither the plan nor its
fingerprint qualifies executable text or a callable generation.

Canonical X and Y registers and the process-owned return and catch frames
remain the execution and root authority. This source plan creates no native
root bank, frame stack or scheduler owner. The runtime must separately bind the
exact generation and preserve canonical state across linked calls and escapes,
as specified by the [canonical run contract](../design/s4-native-frames-and-links.md#canonical-state-native-run).

## Integer recursion parked-parent component

The actual integer recursion compiler now joins its emitted two-word parent
push, restore and return-dispatch operations to an opaque component schema.
Each record contains writable caller Y0 followed by a non-term semantic
call-return coordinate. Construction verifies the complete emitted call-return
inventory against every exact fused member's owned execution IR. The schema
borrows that complete IR and requires exact equality when rebound; it is not a
persistent identity or a whole-function statepoint certificate.

An independent record verifier checks the full allocated extent, bounded
capacity, active prefix and each semantic continuation coordinate. It returns
only active root word ordinals and exact reconstruction actions. Inactive rows
contribute no roots. Runtime still must qualify the selected words through the
term owner's complete root loan and retain the exact binding and run leases.
A scalar-only refusal is never a reconstructed activation. The process-owned
bank uses typed `NativeIntegerParentWord` rows with the same 16-byte ABI layout.
Verification and root iteration borrow those rows directly; only `y0` is a
term, and the return coordinate never enters a root slice. Current-frame
before-instruction exits remain distinct from V1 operation descriptors: guard
and overflow deoptimization re-executes original bytecode before its operation,
so no exception result or completed action is fabricated.

## Before-instruction integer reconstruction

The actual integer emitter also consumes a transient before-instruction schema
join. It verifies every reconstructible cold exit's current stores, reloads,
source metadata and exact subtraction phase against actual CLIF before the
native-statepoint producer joins those facts to the sealed initialization and
parked-parent authorities. Current initialized X0 through X3 and active Y0
through Y1 are writable roots; uninitialized Y is a NonValue reconstruction
slot, never a term root. The two-word current Y extent is shared by the emitter,
entry adapter and original interpreter publication. Recursive parent records
retain their independent one-word Y0 contract. Non-tail external calls may
carry zero through three arguments through the existing source-bound action.
A zero-argument action has an empty input prefix but retains the original
X-clobber, X0 return definition, frame-preserving transfer and exact successor
checks. It grants no additional register extent or reconstruction rule.
The independent current-frame verifier requires exact source and bank extents.

The original instruction has not executed. Exception construction and outgoing
semantic actions stay deferred to original bytecode; no class, reason or trace
result is invented. A checked static debit receipt belongs to that exact
source. Charged native reload branches enter after the actual subtraction,
then poll again; uncharged sources retain normal debit on original execution.
The static receipt cannot skip interpreter debit: the runtime must join it to
the real exit, exact binding lease and consumed RunLease to mint a one-use
resume permit. Invalid entry refusal is scalar-only and uncharged. Completed
returns have no before-instruction resume certificate. The new join does not
reinterpret V1 whole-operation descriptors, select a persistent product or
activate generated entry.

## Out of scope

### Out of domain

- BEAM instruction semantics and control-flow analysis. `dreamvm-ir` remains
  their sole authority.
- Cranelift lowering, register allocation, object emission, executable-memory
  ownership, and machine-code inspection. These belong to
  `dreamvm-jit-cranelift` and later backend adapters.
- Native artifact encoding, helper ABI, executable symbols, and VM-neutral
  artifact identity. These belong to `dreamvm-native-code`.
- A borrowed process execution capability. `ExecutionState<'run>` must be
  constructed beside the real scheduler `RunLease`, published activation, and
  root inventory.
- A cold side-exit owner. `NativeExitRecord` must be constructed beside the
  real compact spill, resident-state transfer, attachment pins, reduction and
  effect state, and code-binding lease.
- Compiler admission, cache selection, runtime publication, dispatch, and
  generated execution.

### Deferred

- Durable certificates wait for a real canonical semantic fingerprint and an
  independently verified runtime binding. The current certificate borrows the
  complete execution overlay and cannot enter an object manifest. The
  rejection-only audit packet is not that fingerprint, and a zero, empty,
  absent, version-only, or sentinel value cannot stand in for one.
- Whole-operation evidence constructors remain absent until their owning
  compiler analyses exist. The parked-parent component has its own narrow
  production verifier beside the actual emitted record consumer. Missing storage, materialization, synchronization, action,
  effect, exception, reduction, or interrupt evidence rejects rather than
  selecting a default.
- Single-commit effects remain blocked until one authority supplies exact
  prepare, commit-receipt, post-commit, and resume policy. The static schema
  does not invent a runtime phase carrier or infer a commit from an opcode.
- Folded UTF commands inside `bs_match` remain rejected through an explicit
  unresolved semantic proof because the pinned OTP compiler does not emit
  those command forms.
- OTP-emitted `bs_match` commands remain rejected even with `live = 0` because
  structural IR cannot yet carry the outer validator's concrete match-context
  type or whole-frame Y-initialization proof. `get_tail` additionally needs the
  tail unit from that context type, and nonzero live prefixes need
  `verify_live/2`'s initialized-X proof. Their logical statepoints, roots, and
  effects remain visible without actions or certificates.
- `catch_end` construction sites retain sparse roots and effects. Exact site
  facts exist for a collector-safe exception path, but an unknown restored Y
  slot withholds both facts. Even proven sites cannot certify until the compiler
  supplies every later evidence inventory.
- Runtime binding and publication wait for the scheduler-local bank, exact
  activation spill, unified root inventory, and code-lifetime protocols.

## Authority and dependency direction

The crate depends only on `dreamvm-ir` among DREAM runtime crates. The
descriptor retains source-stable semantic identities and logical values. It
does not retain packed atom indices, registry-local BIF handles, VM pointers,
module generations, literal attachments, helper addresses, executable text,
or scheduler epochs.

`dreamvm-jit-cranelift` depends downward on this crate for both live and object
compiler products. A later scheduler runtime may also depend on this crate's
verified data without depending on Cranelift. VM-local `CodeBinding` authority
is an independent later join, never inferred from a source digest or
descriptor ordinal.

ADR 0042 reserves ABI major 2 and the `ExecutionWordV1` family without
constructing an executable product for them. This crate does not choose their
ABI minor, provider layouts, persistent tag, or statepoint fingerprint.

ADR 0044's typed platform-unwind disposition is a text-lifetime fact, not a
statepoint or BEAM-exit fact. `NotRegisteredForProduct` does not mean that a
definition has no semantic unwind, exception, deoptimization, or root
boundary. A future registered platform unwind table is owned and deregistered
by `TextArtifact`; this crate continues to own only verified statepoint
descriptors and semantic reconstruction evidence.

## Selected compiler observation boundary

The current backend-dataflow audit and its result types remain crate-private,
and no live or object compiler path invokes them. The smallest pre-term
consumer replaces that private return shape with
`BackendDataflowAuditPacketV1` and attaches it only to the opt-in current-native
observation packet after exact execution-IR binding.

This crate owns the packet version, canonical site and root ordering,
structural and memory counter meanings, resource limits, and typed rejection
vocabulary. The packet owns every returned identity, site, root, observation,
and rejection. It retains no borrow of `CompilerExecutionIr` and contains no
certificate or executable authority. `dreamvm-jit-cranelift` owns the join to
observed live and object definition evidence; it may not reinterpret roots or
turn rejection into compiler admission.

V1 keeps the existing 100-million-work-unit and 256-MiB liveness-storage
limits. The simultaneous-capacity ledger covers returned sites and roots plus
verifier-only partial evidence. One canonical primary blocker bounds retained
failure detail. A packet-version change is required when field meaning,
ordering, bounds, or failure interpretation changes, independently of a static
statepoint-schema version change.

The packet does not enter an object manifest, persistent cache, runtime
binding, scheduler root scope, dispatch table, or generated entry. Runtime
admission remains closed until the term and storage owners selected by ADR
0041 exist in production and a production `RunLease`, scheduler-local
execution-word bank, exact activation spill, and code-binding lease join them.
ADR 0044 P1 through P3 may therefore complete and reclaim real text while
every definition still remains ineligible for statepoint-based generated
admission.
The first dynamic native root segment must enter ADR 0041's root authority
under that same lease; external words remain pinned by their exact selected
storage owners rather than a parallel native owner. The complete statepoint
contract and bridge-deletion ledger live in the
[native statepoint kernel](../design/native/native-statepoint-kernel.md), while
the product and binding order lives in the
[native execution contract](../design/native/native-execution-contract.md).

ADR 0041's Slice 5a compatibility adapter now reserves three internal native
root subkinds: active statepoint, suspended activation, and parked parent
continuation. All are zero-root today. The parked-parent proof is separate
from the current active and suspended proof and is justified by the exhaustive
proof that `NativeRecursionContinuation` contains no process-heap term words.
Its module and site `Arc`s and `Vec<usize>` continuation stack remain ordinary
detached reconstruction state. The separate transient `UnwoundFrame` path
owns rooted `Vec<Term>` Y frames and is not covered by the parked-parent zero
proof. Production cannot construct the adapter's dynamic arm, and verification
rejects it explicitly. A later dynamic parked parent may contribute only an
exact compact process-owned `ExecutionWord` spill. Rust stacks, futures, TLS,
raw native frames, and opaque host scanners are not statepoint root providers.

## Invariants

- `CompilerExecutionIr` is the only source of reachability, structural state,
  logical accesses, statepoints, actions, effects, and unresolved proofs.
- Descriptor construction is private to the verifier. Public callers can read
  a certificate but cannot forge one with plausible fields.
- Every compiler result names one exact source, subsite, and statepoint reason.
- Root, materialization, synchronization input, synchronization output, and
  reload inventories remain separate sparse sets.
- Every root is a dynamic term word with one writable canonical location and
  also appears in the materialization inventory.
- Every allowed action and exception reconstruction input is materialized.
- Every action requirement retains its exact `ExecutionAction`, including
  canonical `InstructionSite` source and target, outcome kind, register
  definitions, and frame transfer.
  The statepoint join rejects unless every contained action source is exactly
  the joined site; private constructors are not treated as sufficient proof.
  Every effect requirement retains its exact `SemanticEffect` and protocol.
- Exception action ordinals are bounds-checked references into that exact
  action inventory, so handler and restore-frame semantics remain available
  without a second copy.
- An absent compiler inventory is different from a proved empty inventory.
- Proof-dependent facts, unavailable site facts, duplicate identities, invalid
  locations, and missing policy reject the complete certificate.
- Missing reduction and interrupt policy has no sentinel descriptor value.
  Missing single-commit phase and receipt policy is a separate typed blocker.
- Descriptor and blocker order follows canonical source order. Hash maps and
  sets are lookup aids only.

## Performance budget

Descriptor verification runs outside generated execution. Its work is linear
or sorting-bounded in the exact semantic and compiler inventories. The
backend-dataflow producer bounds one function to 100 million deterministic
work units and 256 MiB of analysis storage, with checked counter and byte
arithmetic. It preflights logical payload before reservation, charges the
allocator-visible `Vec` capacity only after a successful reservation, and
retains a monotonic simultaneous-capacity peak while releasing completed
analysis phases from the current-retained counter. Fixed dataflow matrices,
indexes, predecessor storage, and worklists therefore stop contributing before
verifier-only partial results are created. Schema counters, requested byte
products and sums, and the primary verifier indexes use checked arithmetic and
fallible reservation. Returned roots, returned sites, and verifier-only partial
results remain vector-backed so no infallible shrink conversion is hidden at
an ownership boundary. Input execution-IR capacity remains source ownership;
each liveness-owned clone is reserved fallibly and charged by observed
capacity. Allocator headers and byte rounding that Rust's safe collection API
does not expose remain unavailable rather than fabricated.
The blocker inventory reserves before every growth and retains an emergency
slot for the typed allocation blocker, then omits later diagnostics. A
terminal resource failure outside an active blocker pass, including checked
post-verification observation, is represented without allocating a diagnostic
vector. The execution-overlay requested-byte field covers projected node,
subsite, action, and direct payload storage. It excludes allocator headers and
capacity slack, and it does not count the simultaneously live `FunctionFacts`
source from which the owned overlay is currently cloned. That duplication is
compiler-only memory, not certificate or process-resident memory. A later
single-owner compiler handoff deletes the duplicate; until then, peak-memory
measurement must add both owners and allocator capacity rather than treating
this field as a complete compiler peak. Unavailable overhead is not fabricated.

## Verification

- Real `.beam` fixtures prove sparse and prefix roots, handler and trim frame
  transfers, exact source identity, and lossless execution-IR binding.
- The first compiler consumer must make observed live-JIT and object-AOT
  products over the same real `.beam` execution overlay return identical V1
  source, site, root, counter, and rejection inventories without changing
  native entry, cache, publication, or completion counters.
- Real `bin_match` proves that command-local roots remain visible while missing
  context type, whole-frame Y initialization, and initialized-X provenance
  withhold actions and reject certification. Real `try_catch_test:catch_throw/1`
  proves sparse `catch_end` roots and exact collector-safe subsite facts; a
  constructed exception path pins the typed unknown-Y blocker, and empty
  compiler evidence still rejects the proven real sites precisely as missing
  statepoint results. Separate exact instruction sites prove handler
  reconstruction recipes.
- Constructed command lists prove every positive ensure unit is accepted by the
  command replay, fixed extraction subtracts encoded `Size`, and invalid ensure
  units, equality widths, insufficient budgets, variable binary size, get-tail
  reset, poisoned suffixes, context gaps, and action-source disagreement remain
  typed, fail-closed inputs rather than success-only certificates.
- Mutation tests remove, duplicate, reorder, mistype, or misattribute every
  evidence family and require a typed rejection with no partial certificate.
- Boundary tests cover large sparse register indices, checked work and memory
  limits, invalid frame mappings, and allocation failure paths that can be
  exercised deterministically.
- Real handler fixtures prove that exception recipes resolve to retained exact
  actions carrying the authoritative handler-frame restore. Real mailbox
  fixtures prove that missing single-commit policy rejects explicitly.
- Both default and term-kernel migration feature graphs consume the same safe
  descriptor implementation.
- `just gate` remains the commit checkpoint. Production generated execution is
  unchanged by this crate.

### Owned integer recursion reconstruction

The actual integer emitter seals its verified before-instruction descriptors
before Cranelift mutates the original function during code generation. Sealing
produces an opaque ownership handoff. Attaching the moved semantic member vector
recomputes the canonical digest and rejects any difference without deep-cloning
IR, actions or descriptor payloads. The resulting owned packet retains complete
member IR, current-root descriptors, exact paid debit phases, resume selectors
and the sorted repeated-parent return directory after the compiler context drops.
Its current-bank and parent-record consumers preserve exact extent and active
prefix checks. Raw words still require the term owner's qualified root loan.

The packet digest uses SHA-256 over a versioned domain, explicit numeric variant
tags, little-endian integers and length-prefixed byte strings and sequences.
Member and node order, canonical MFA, raw source digest, all retained semantic
uses/definitions/effects/statepoints/actions/transfers, current frame extent,
root locations, paid phase, source-derived resume selector, bank widths, word
size, metadata width, parent roles and bound are included. Synthetic source,
missing semantic outcomes, handlers, internal subsites and unsupported semantic
variants reject. Encoding has the same bounded member/instruction/site domain
as the initial integer product. No Debug output or host-sized encoding enters
the digest. Public ownership attachment has no descriptor or digest setter.

This fingerprint is reconstruction identity, not executable generation
identity. The compiler product must additionally bind the actual object,
selected entry adapter and physical context geometry. Code binding and exact
RunLease admission remain separate runtime authority joins. The existing whole
operation schema certificate remains transient and its meaning is unchanged.


The owned integer reconstruction packet reports its requested retained heap
payload with checked arithmetic. This includes vector capacity, exact boxed IR
and semantic slices, nested action transfers, sparse root vectors and current
root descriptors. The service separately accounts its inline owner; this
observation grants no native admission or execution authority.

## External caller reconstruction

The owned integer packet uses canonical before-instruction encoding V2. It
binds the allocated-frame role separately from Y extent, including the saved
continuation word of an allocated zero-slot frame. Ordered external-call
obligations bind the actual owned semantic action, import MFA, debit and normal
successor. Returning successors require a complete emitted bank, actual X0,
clobbered X1 and no additional paid debit. The initial emitter admits only
zero-cost successor instructions. The local parked-parent component covers
local CallReturn records. Qualified warmed non-tail external handoffs can
retain the current bank and those native parents through the original caller
attachment; fallback and frame observation reconstruct ordinary interpreter
frames from the same packet. No obligation resolves a callee or admits a
generation.

The owned selected packet retains whether its verified reachable actions
contain an external call. This immutable fact derives from the same actions
bound by the canonical fingerprint at ownership attachment, with no caller
setter. Runtime invocation reads it directly instead of rescanning every
publication source. Exact external-site lookup still qualifies actual exits.

The term-control plan owns an explicit canonical fingerprint of the complete
ordered semantic IR and exact source flow, opcode debit, and pre-effect poll
obligations. Its tuple/map and bounded loop encoding is separate from the
integer packet domain; it does not broaden the integer product. Unsupported
semantic effects or instruction subsites still refuse. The digest grants no
generation, helper, or invocation authority.

The clause plan admits exact equality guards and register swaps using the
original initialization proof. A local tail call outside the sealed
same-function loop contract remains a before-instruction escape, with no
executed call debit or invented callee continuation. Its source commitment
still retains the original call effects. Other backward control edges remain
refused.
