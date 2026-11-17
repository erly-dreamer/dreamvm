# dreamvm-jit-cranelift

`dreamvm-jit-cranelift` lowers supported `dreamvm-ir::DreamModule` regions
to closed native objects with Cranelift. Admission and artifact inspection
remain available. The selected private bridges supply actual binding and
invocation consumers under the original resident execution loan. BEAM
semantics and reduction costs remain canonical interpreter definitions.
Unsupported regions produce typed admission errors.

Applications normally reach the JIT through `dreamvm` or the `dreamvm-native`
runtime facade. The crate's direct API is for runtime composition, diagnostics,
and tests.

## Selected product contracts

The selected integer product is ABI 2.2, persistent discriminant 12. The
existing `execution-word-jit` default includes one bounded already-loaded
user-module CallExt child. Retired ABI 2.0 and 2.1 artifacts are rejected;
their emission, layout and invocation alternatives are removed. Interpreter-only builds
retain `--no-default-features`. Completed-CLIF qualification and the sealed
finished-object proof remain mandatory before integer text can execute.
Scoped term-control ABI 3.0 retains its separate contract. The ADR 0057
prepared-effect candidate was rejected and deleted; its product and role
identities are unrecognized.

This selects bounded capability with an explicit gain/cost tradeoff. The
[ordinary callback comparison](../perf/runs/scalar-binary-match-2026-10-30.md)
qualifies large parser gains with measured ring and startup costs and unresolved
small server cost. Exact products, settings and figures belong in that report.
Broad S4, native lifecycle, general same-pid reconstruction and original-basket
recovery remain open under their owning contracts.

Built-in nomination caches exact-generation, exact-head source refusals on
the activated module separately for each product. Explicit NoDefinitions or
UnsupportedHead results may settle that negative fact after the ordinary cold
observation policy. InterpreterOnly also records successful ownership and
does not suffice. Missing/pending text and transient failures remain retryable.
Successful ownership never sets the activated cold-refusal sentinel, including
a build that finishes between the probe and its follow-up request.
Integer short-leaf refusal is nomination policy only; ready-entry and
machine-child eligibility remain independent. Custom entry probes retain their
own policy and do not consume built-in refusal facts. The built-in consumer
combines exact product source refusals with its generation-local integer
nomination skip bit before argument or callable searches. This proof applies
only to nomination; ready-only integer and machine-child entry stay separate.

Machine-child admission requires one qualified external source, a closed
integer child, current policy/epoch, an already-loaded target and both bank
and escape storage admissions. Caller and callee guards observe their own
per-module callable epochs, so unrelated loads do not invalidate the pair.
VM-wide observation remains where required; a code trace barrier advances
both the shared epoch and all allocated module epochs. Preparation reuses a
classified import cell when its positive receipt matches the target module
epoch and its export link admits an exact current `CallableGenerationLease`.
Cold or stale links use canonical resolution. Cold or refused preparation
retains ordinary CallOut, arithmetic projection or post-exit ready transfer.
Multiple-source callers and children with external calls still use those
host-loop consumers.
Binary, forwarded-BIF and fixed-counter projections remain real operations.
They share the selected integer product and original owners, not an ABI
selector or a second execution authority.

An admitted machine child borrows the sealed private integer body from its
exact bound artifact. The binder checks the canonical context headers once
within the original reader loan; the generated caller passes the body its
already prepared bank and scalar inputs directly. Its source, successor,
epoch, budget, bank separation, receipt and escape checks still run at every
call. Ordinary top-level invocation retains the public three-context entry
and its malformed-context refusal. The integer lowering schema and provider
layout fingerprint distinguish the private call contract from older text.

All generated Small result guards use the term owner's canonical signed
i60 bounds. Overflow beyond that range returns to the original bytecode
before publishing a noncanonical immediate, including values that fit the
selected word's spare payload bits. The existing artifact admission schema
changes with this policy for static and integer providers.
Exact schema validation rejects artifacts compiled with the former wider
range; native context layouts and their ABI versions are unchanged. Scoped
term-control text delegates original operations to the runtime helper without
embedding Small bounds, so it retains its existing artifact policy version.

One uninterrupted native reader can reuse its original integer entry adapter.
The adapter borrows the same fixed X/Y, parent and metadata banks until that
invocation ends. Temporary safe bank borrows end before each machine call;
reentry refreshes reduction, selector and parent-count fields and re-derives
the bank pointers from the stored borrows. The sealed
entry, generated header checks, epoch and packet validation, refusal snapshots
and publication path remain unchanged. No adapter survives suspension or GC.

The scalar bit-syntax spike admits existing-context reuse and bounded
unsigned big-endian Small extraction through before-instruction handoffs.
Small `band`, `bor` and `bxor` use the existing tagged arithmetic path. The
shared reader invokes the original match evaluator and prepares canonical
outputs before committing the original cursor. Context creation, unsupported
commands and non-scalar results retain ordinary bytecode. Zero-debit successor
and failure-label reloads use the same source-bound mechanism as external
projection. No generated binary pointer or independent parser is introduced.

### Scoped scalar binary callback

[ADR 0065](../decisions/0065-scoped-scalar-binary-match-helper.md) selects
ABI 2.2 under the existing execution-word default. The compiler seals bounded
`BsStartMatch3`, `BsStartMatch4` and `BsMatch` rows from the actual instruction
and requires local normal and failure blocks.
It retains the original module and exact generation binding. Scalar command
metadata is prepared once from that instruction and compared during binding;
callbacks borrow the prepared commands without rereading IR. A
helper-bearing artifact is refused before machine-child admission; an ordinary
external handoff may later enter it with its own reader. Nonhelper children
retain their existing path.

One synchronous callback borrows the original reader and disjoint fixed scalar
scratch. It qualifies the current owner and epoch and uses the canonical match
evaluator and cursor lease. The callback prepares all Small results before the
cursor commits; generated code assigns the proven outputs before any call,
poll or exit. Mismatch and before-instruction fallback preserve the original
cursor and bank. A protocol refusal and a contained panic settle separately;
no panic crosses generated frames. Scalar evaluation writes only fixed scratch;
a valid non-Small result declines before publication without constructing a
BigInt. Canonical interpreted extraction retains its separate numeric path.

The independent completed-CLIF check closes the exact call, source, bank,
status and poll shapes, including unreachable instructions. It trusts the
qualified FunctionBuilder register capture and Cranelift lowering, and joins the
same emitted context to the finished-object hash and closed relocation
inventory. The Rust FFI adapter holds only invocation-local loans. Its Miri
and pointer property checks do not execute generated code; the scheduled fault
controls exercise the callback. Lifecycle and pinned-OTP differential controls
cover the selected path; the measured execution trade is documented in the ADR.

The selected integer body admits a singleton self-tail call through its
existing charged member boundary. It retains the ordinary initialized-word,
register, frame, debit, poll and publication checks; other local calls still
require their original recursive group qualification.

Non-tail recursion admits the existing one- or two-argument bank and one
initialized Y0 parent word. Two-argument non-tail calls use the existing tagged
transport so moves, saved parents and returns can preserve an opaque resident
term. Numeric operations still guard Small inputs and deoptimize at the exact
source on mismatch or overflow. Immediate Internal PIDs retain their opaque
resident word through native banks and returns; numeric lowering does not
project their identity or treat them as Small values. No tuple field or binary payload is read by
generated code. Ordinary scalar groups and tail cycles retain their prior
payload representation, slot debit, interrupt polls and parent capacity.
The real `rec_hold:hold/2` consumer keeps a tuple with a binary child through a
native yield and full collection, then resumes from the relocated canonical
bank. A one-record parent control deoptimizes without losing that same term;
an independent interpreter run and pinned OTP preserve the exact result.

Small multiplication uses the existing charged arithmetic boundary. Its
signed high half must equal the low half's sign extension, and that faithful
product must fit the canonical Small range. A refused product leaves the
original operands and destination for exact-source bytecode execution;
non-Small numeric inputs retain the same handoff. No wider native number or
allocation path is introduced. The original `lattice_loop:run/2` and
`factorial:fact/1` consumers cover charged tail execution and recursive
returns. A separate real numeric-edge fixture checks negative and zero
products, both Small boundaries and signed machine overflow against the
independent interpreter and pinned OTP. These laws qualify capability, not
a performance gain or a change to nomination policy.
A refused entry preserves its input resume selector as well as every word,
debit, epoch and parent count. In particular, a fresh selector remains zero;
an entry coordinate cannot substitute for this unchanged-refusal receipt.
The numeric-edge fixture retains a boxed bytecode result through that refusal
and checks its exact return independently of the multiplication deopt cases.

The bounded current integer bank includes X0 through X3 and two Y spills.
Emitter checks, statepoint extents, typed entry storage and interpreter
reconstruction share that contract. Bank widths remain part of the packet and
provider fingerprints; larger banks and frames retain bytecode fallback.
Recursive parent records still save only Y0 and require a one-word frame.
Non-tail external calls admit zero through three arguments through the same
source-bound handoff. Zero arguments publish an empty canonical X argument
slice while Y and native parents retain their actual terms. An atom literal
move exits before its instruction for ordinary literal activation.

The integer producer shares SCC discovery and Y-depth analysis with the
historical compiler through a private emitter selection. Only integer-body
selection admits non-tail external calls inside recursive members. The
historical object emitter and its public compiler wrappers retain their
external-call refusal. The existing integer lowerer and statepoint sealing
prove initialized terms, handler state, frames and zero-debit successors;
the shared discovery pass adds no alternate proof authority. The integer
artifact admission schema distinguishes this source domain without changing
the execution ABI or parent-bank layout. Real recursive opaque-term fixtures
exercise an external call during unwind and a paused base call beneath active
native parents, including an external callee with no arguments.

Integer source preparation shares the consumer's existing short scalar leaf
nomination policy and existing entry refusal. Passthrough entries and leading
atom-literal handoffs cannot perform native computation before returning to
bytecode; entries containing unsupported integer instructions are also not
nominated. Those entries and declined short leaves cannot prevent a later
eligible loop from receiving native text. Ordinary integer
requests qualify the exact function entry and arity in the existing bounded
store. Each selected artifact keeps its own packet and exact generation
binding; the same VM owner accounts for all entries. An unsupported head's
weak refusal is scoped to that entry and generation, while a complete-source
refusal keeps its separate meaning. Readiness and cold observation share one
current store borrow. This does not inline external calls or broaden scalar
operand and frame restrictions.

A local tail into a function outside the current recursion group remains a
typed native preparation refusal. The real exported `jit_tailchain:run/1`
consumer distinguishes this guard-only wrapper from its charged native
ping/pong cycle. Admitting the wrapper would change the canonical prebuild
choice without performing useful native arithmetic before its tail escape.
A future extension needs a consumer with useful work before that boundary and
complete-operation evidence, rather than weakening nomination to increase
entry counts. Ordinary bytecode preserves this local call's generation and
arguments; the existing native cycle still yields and resumes normally.

The integer emitter supports bounded register swaps using the original
initialization proof. Raw BEAM `call_last` already lowers to the existing
deallocation and tail-call pair with its original provenance.

The private runtime bridge may project a current exported scalar arithmetic
leaf and complete its checked add, subtract or multiply within the same loan.
It captures only numeric operation data, compares the VM code/policy epoch
before every use, and charges the leaf's original return cost. Insufficient
budget, overflow, unsupported bodies and changed code keep ordinary external
dispatch. Scalar scratch is reused across that dispatch and reloaded from
the canonical stacks. This prototype does not qualify broader external
effects, all reload races or scheduler fairness.

A projected scalar leaf names its source and successor from the original
sealed packet. It selects that captured source directly; complete site lookup
is deferred until frame publication or external parking. Parent checks, epoch
checks, scalar bounds and the original fallback stay in the same boundary.

The recovery prototype also transports qualified inert resident words through
the bounded bank's moves, swaps, parent spills and returns. Bodies containing
external calls or a nil literal use tagged words; pure scalar bodies retain
their payload representation. Small-only operations guard tagged inputs and
deoptimize at their original instruction. Dead physical cells always hold
canonical nil, independently of the body's internal representation.

The existing external-call bridge can ask the original interpreter heap loan
to probe the selected BIF's canonical argument-forwarding provider. It retains
only the BIF reference and source coordinates, returns the original argument,
and charges the provider's cost. It does not clone the BIF table or introduce
another append implementation. A declined probe retains ordinary dispatch.
The bridge can also invoke the source-selected counters:add/3 body under the
original heap loan with Small index and delta operands. Its canonical fixed
result word is prepared before the effect, and its existing cost evaluator
charges the invocation. Changed epochs, insufficient budget and argument
rejection retain ordinary dispatch. No separate counter update kernel or
retained resource provider is introduced. Rejected arguments can repeat pure
validation when the ordinary path publishes their exception.

Argument forwarding requires the original Dispatcher's inactive-observer
qualification. The reader retains the actual trace-pattern generation and
debugger attachment gate and checks them before host projection. A context
without that qualification, including a process-only loan, keeps ordinary
dispatch. Debugger capability configuration is not attachment, and callable
epoch alone does not qualify mutable observers.

The real `callext_bif_loop` fixture exercises this forwarding path through the
ordinary default Scheduler, including cold nomination rather than a direct
service request. Its singleton `[0] ++ []` case checks the exact CallExt
source, generated exits, source debit and whole-call reduction total against
an independent interpreter run. A multi-cell input checks that a declined
projection keeps the original BIF fallback and reduction total. These controls
qualify the current default consumer path; they do not measure per-call BIF
lookup cost or establish broader performance recovery.

[ADR 0064](../decisions/0064-repeated-pure-bif-forwarding.md) selects the
reader-scoped continuation as ordinary ABI 2.2 behavior. After the canonical
probe first admits a constant-cost forwarding case, an opaque reader binding
qualifies the exact BIF, source, successor, original argument words and
selected ordinal. Generated code checks the current tagged operands, callable
epoch, actual trace generation, actual debugger attachment and strict
remaining budget. It pays the original entry-plus-body debit once and
continues at the sealed successor with the selected current operand in X0 and
canonical nil in X1..X3. The CallReturn transfer defines X0 and invalidates
the higher X words. A changed observer, word, source, or budget returns to the
original unpaid CallExt and canonical fallback. There is no generated heap
inspection, callback, second BIF provider or additional root bank.

The target borrows the original reader and ends before refill, collection,
suspension, publication or owner transfer. The existing entry adapter remains
reusable; only replacement of a qualified target ends and rebuilds its borrow.
The public three-context and private thirteen-argument body signatures stay
unchanged. Admission schema 5 and the 48-byte code prefix identify the selected
layout; its fingerprint binds the prefix and guard/debit meaning. Older
schema/layouts cannot bind to the product. The completed-object check verifies
guarded memory, atomic observer loads, the single debit, current operands and
successor flow. Argument-dependent `++/2` costs remain on each original host
projection, and interpreter comparison retains exact output and reductions.
Runtime controls also cover trace/debugger publication, exact-budget refusal,
collection and resume, artifact rejection, reload and machine-child
composition.

Physical publication checks join each store to its recorded emitted word; the
interpreter requalifies resident words before publication. This selected
forwarding case does not expand the broader native lifecycle, compound-root
coverage or fairness contract.

Repeated synchronous projections share the interpreter's existing lexical
term reader for one uninterrupted native invocation. The generated body keeps
its original bounded bank, debit and epoch checks. The shared reader drops
before ordinary result or frame publication and every suspension or external
park; only canonical words and source coordinates remain in scratch.

Compound-input nomination shares the emitter's instruction admission check
before accessing the native service. A definitively unsupported immutable
head is recorded in the module's existing skip bitmap; later direct calls
decline before callable/readiness work. Optional native products retain their
distinct readiness route. The bit grants no execution authority and affects
only eligibility. This prototype still needs review of shared module/BIF
table compositions before production qualification.

A compound-input pure external tail trampoline declines through the existing
bitmap. A head whose initial source markers, moves, swaps and frame operations
reach an atom-literal move before any computation or call also declines.
That move deoptimizes immediately, adding admission and publication without
native work. Other wrappers remain eligible because a projected callee can
perform arithmetic in the same native invocation.

The ignored `default_policy_native_transaction_census` test runs the real
ring, gen_server and integer-control fixtures through the selected factory
and scheduler without forced artifacts or changed cold thresholds. Its
minimal test-runtime identity differs from the CLI bundle. Source-wide
policy checks and invocation counts, exact-head cold/readiness snapshots and
the selected interpreter callsite are distinct observations. Compiler
completion is asynchronous, so final snapshots are momentary. Run it with
`cargo test --locked --no-fail-fast -p dreamvm-jit-cranelift --lib --features test-observability
default_policy_native_transaction_census -- --ignored --nocapture
--test-threads=1`. This diagnostic establishes neither release timing nor
complete transaction coverage.

ADR 0054 selects the scoped term-control product and its distinct ABI 3.0.
Its prepared producer emits a closed entry, clause body and operation thunk
from the native-statepoint owner's exact tuple/map and bounded loop plans.
Generated code reads or writes no termword bank. The original interpreter
lender owns canonical operations, grouped tuple reads, debit and poll receipts,
and move-only pending and Return requests. The scheduler lends its existing
workspace, term lease, identity, atoms and epoch through that same scope.
Real tuple/map fixtures exercise source and physical emission together with
original scheduled operations. Complete transaction qualification and measured
performance acceptance remain separate gates.

The real `native_gen_server_transaction` callback retains a compound request
through self-send, an externally released receive, forced collection, a linked
Rustler function and dictionary update before replying. Its consumer runs both
an independent interpreter and scoped native execution, loads the real Rustler
wrapper in that same execution, and observes the server's actual waiting state
before releasing its receive. The native proof joins the original mailbox
operations, each returning-call debit and the callback's final native Return.
Compiler admission alone cannot qualify an interpreted callback suffix.

Returning calls use the existing original caller-frame attachment. Rootless
scoped coordinates do not manufacture an executable retirement owner. Ordinary
Return moves the actual restored caller owner back into its Dispatcher before
the lexical loan. Before-instruction budget stops yield at their original
source and reborrow a fresh Dispatcher rather than retaining a context-free
effect continuation. The exact opcode predicate is shared by preflight and
ordinary operation dispatch so the sealed producer and consumer cannot disagree
about AllocateHeap or message operations. The product remains default off;
resource refusal, tracing, terminal and performance qualification are open.

The ABI 3.3 mixed scalar and canonical CallExt experiment and the ABI 3.4
complete borrowed-loop candidate were rejected after their complete-row CPU
gates failed. Their JIT features, providers, loaders, and invocation paths
have been removed. The maintained source history and measurements remain in
their ADRs and performance records. Neither candidate grants current product
support or changes the ABI 2.2 integer and ABI 3.0 term-control products.

The [AOT design](../design/native/aot-compilation.md) records the private product
boundary and the conditions for reopening public support. This scope remains
authoritative for the JIT and artifact-planning contracts implemented here.
The selected
[native execution contract](../design/native/native-execution-contract.md)
defines the closed-product and VM-generation binding contracts. The
[native publication and binding frontier inventory](../design/native/native-publication-frontier-inventory.md)
applies that contract and
[ADR 0042](../decisions/0042-native-execution-products-and-generation-bindings.md)
to the publication and binding routes. Artifact-key-v2 and typed candidate
fallback are active. The existing execution-word default selects bounded ABI 2.2 integer
recursion through `ExecutionWordIntegerScalarBinaryAbi22` under ADR 0065;
unsupported regions continue in the interpreter. `LegacyOwningAbi12` remains
recognizable as historical artifact metadata and a typed unavailable execution
product. It grants no runtime binding or invocation authority.
[ADR 0044](../decisions/0044-per-artifact-native-text-ownership.md) now selects
the safe closed-object loader, by-value `TextArtifact` maps, bounded VM-local
store, and P1 through P4 ordering for that continuation. The private P1
loader, reclaim evidence, owner-local accounting, P2 closed artifact seal, and
P3 bounded VM-local store supply the selected execution service. A private
worker consumes one exact prepared build through object
emission, P1 load, and P2 seal. The store owns the sealed result by exact
artifact identity and deduplicates provisional same-source construction. A
non-default, pointer-free tool diagnostic and the xtask corpus command supply
the representative evidence behind the selected fixed envelope. Ordinary
execution uses the paired service request and binding consumers. Concurrency
limits remain explicit conservative admission policy rather than measured
corpus facts.
The backend retains the move-only half of one construction pairing while the
same VM's code server retains its other half. P4 selects exact one-shot
generation claims and late admission qualification. The selected design has a
bounded service directory with one weak-callable generation owner and multiple
exact artifact views when needed. The owner consumes the sole generation
admission; each later view reserves its own metadata and revalidates that
admission against the paired service and live route. Only active invocation
retains an ordinary callable lease. `NativeCodeService` now stores one
generation admission owner beneath distinct exact artifact views and
revalidates the retained admission when adding a view. The direct
`execution-word-jit` feature selects the bounded ABI 2.2 resident execution
bridge and fresh paired factory under ADR 0053. Broader native lifecycle,
same-pid reconstruction and integrated performance qualification remain open.
`LegacyOwningAbi12` is ineligible for runtime binding.
Portable literal coordinates already remain pointer-free until an exact
activated module binds them for the legacy product.

The scoped term-control runtime product remains ABI 3.0 and feature-gated.
Counter-loop ABI 3.1 qualification was rejected after the complete realistic
`counters_add` row failed to establish the required CPU improvement. Its
product-specific producer and invocation route are removed. The ordinary
default and integer ABI 2.2 product remain unchanged. The default scalar
external-caller park and re-entry path exists, but its qualification remains
open under ADR 0053.

The execution-word compiler emits complete fused small-integer recursion
bodies and cold publication operations for the existing recursion selection.
The shared native-statepoint must-initialized producer uses exact semantic CFG outcome transfers,
rejects unproved argument or Y term roles, and excludes allocation's NonValue
definitions. Generated bodies keep unboxed integers in SSA, guard canonical
small-integer bounds, charge call and return reductions before polling, and
publish tagged current words only on exits. When both small bounds remain
required, wrapping unsigned interval membership checks both together. Existing
operation-local constant proofs can omit an independently impossible half bound;
original deopt, debit and poll behavior is unchanged. Non-tail calls store the saved Y
word and exact semantic call-return coordinate in bounded parent records.
Generated reload arms consume the same current words described by per-site
emitter facts. Internal backward branches without a recursive poll refuse.
Each emitted cold exit and completed return retains its actual CLIF term and
scalar store instructions. Reload facts retain actual loads; parent facts
retain pushes, pops, and the exact emitted call-return dispatch branch. The
complete owned execution IR for each fused member preserves semantic action,
effect, and logical statepoint inventories alongside those physical facts.
The shared invalid-input refusal is separately recorded as scalar-only and
supplies no reconstruction proof. Real fib and tail-chain fixtures exercise
CLIF verification, complete emitted-exit accounting, and object emission.
Compiler construction now validates the actual parent stores, loads and
return branch before joining the native-statepoint owner's repeated-parent
component certificate. Its independent record verifier checks exact active
root ordinals and semantic return coordinates; it supplies no term ownership,
current-frame certificate or execution authority.
Before-instruction compiler construction also validates actual current stores,
reload loads and source metadata against the shared initialization authority.
Its checked static debit receipt names the actual subtraction and exact source.
Charged reload branches enter an after-debit poll block, preventing a second
native debit. Original exception behavior and unexecuted actions stay with
bytecode reconstruction; no exception result is fabricated. Runtime still must
mint its one-use interpreter resume permit beside the real exit, exact binding
and RunLease. No additional phase metadata or caller boolean is introduced.
The selected producer seals the original semantic IR and current/parent packet
before codegen rewrites the Context. Completed returns also qualify actual
term and scalar store instructions, source selector, terminal status and
reduction receipt. The private feature bridge joins these artifacts with exact
generation bindings and the original RunLease and typed interpreter lender.
Integrated acceptance still requires the safety, BEAM and performance
qualification.

Pointer-free object lowering describes the historical owning-term ABI through
private scalar layout records. Literal and select materials are external ETF
artifacts rather than owning VM terms. Canonical integer tags, bit padding,
unsegmented list structure and one-term framing remain part of artifact
identity. The passive ETF material inspector rejects historical map-bearing
literal and select-case material with a typed unavailable-canonicality error:
its former VM atom-table-dependent ordering cannot be recovered by a neutral
codec. It does not invent a new map order. Current scalar material producers
remain supported, as do canonical map-free compounds. Arbitrary loaded module
values, including maps, retain their exact portable image coordinates and have
no graph or depth restriction from this historical material limitation.
Canonicality inspection walks borrowed external values iteratively with
fallible scratch reservation; it creates no VM term owner or runtime roots.
Integer opcode classification reads the canonical BIF registration metadata
and carries no runtime evaluator. Address-shaped fields are machine-word positions,
not pointers, process roots, runtime helpers, or callable bindings. Inspection
retains historical product and helper identities so stale objects remain
recognizable; it does not grant generated execution on the selected runtime.

Layer: 8 (`crates/xtask/src/main.rs::layer_map`)

## Ownership

This crate owns:

- lowering admitted IR regions to Cranelift IR and machine code;
- the generated-function ABI, register frame, and Rust shims used by native
  code;
- bounded VM-local build, artifact, generation-binding and invocation state;
- native yield and unwind records for recursive and process-aware regions;
- the compiler-facing integration seam for the shared static statepoint schema
  and fail-closed verifier used by future live and object lowering; and
- admission decisions for the instruction shapes it can execute safely.

It does not own:

- IR construction or validation, which belong to `dreamvm-ir` and the loader;
- BEAM instruction and BIF semantics, whose canonical implementation remains
  in `dreamvm-interp`, `dreamvm-term`, and the BIF crates;
- processes, run queues, mailboxes, timers, code loading, or garbage
  collection, which remain scheduler and runtime concerns;
- application-facing runtime construction, which belongs to the host-runtime
  and native facade crates.

Runtime execution enters through the selected service and resident execution
loan. Object inspection retains its own admission and diagnostics without
installing a live compiler hook or parallel cache.

## Artifact and service boundaries

Object emission consumes a complete persistent key and one prepared definition
closure. It validates provider dimensions before planning, including when no
native definition is eligible. A no-definition result remains interpreter-only.
Materials contain portable image coordinates and identities rather than
process-owned addresses. Preparation is consumed once; emission does not
replan it.

The private safe loader joins the complete ELF object and manifest before
mapping. Its supported host is 64-bit little-endian x86_64 Linux; unsupported
hosts and Miri return a typed refusal. Checked ranges, alignment, symbols and
local relocations must close over the artifact's admitted text and read-only
material inventories. Cross-artifact, VM-address and material-call edges reject.
Construction uses writable maps, then read-only material and executable text;
it never creates a writable-executable map. The opaque artifact owns both maps
and metadata through final release. A seal or source digest alone grants no
invocation authority.

The VM-local service shares one bounded store and worker across scheduler
siblings. Separate VMs retain independent stores, maps and accounting. Admission
reserves entry, outcome, joiner, build, retained and transient capacity before
work starts. Same-source requests join without blocking a scheduler; capacity,
closed and unavailable outcomes leave interpreter fallback available. Successful
products retain their exact canonical artifact identity and reconstruction
packet. Generation binding and runtime invocation impose separate checks below.

Close seals admission, releases waiters and outcome reservations, and joins the
worker. Physical products and permits must retire before close completes and
before the term domain closes. Concurrent shutdown callers observe the same
completion, including backend unwind. Unpublished failures retire their own
maps and scratch without removing admitted products.

Physical accounting separates mapped pages, retained metadata and transient
build peaks. Shared bytes count once under their actual owner. Opaque allocator
and container overhead remains explicitly unavailable. Saturated snapshots
cannot establish conservation. A contained dependency unwind does not prove
successful unmapping; isolated-child reclaim tests supply that evidence.

The nondefault `native-text-corpus` feature exposes pointer-free build and
budget observations to `cargo xtask native-text-corpus`. It exposes no map,
artifact, binding or invocation capability and adds no ordinary execution
observer. Corpus emission failures remain typed interpreter outcomes, never
placeholder physical actuals. `test-observability` provides source-attributed
compiler and runtime diagnostics; those observations do not qualify ordinary
release timing.

## Compiler and execution contracts

BEAM operations, helper effects, error construction and reductions remain
canonical interpreter/runtime operations. Generated code must publish complete
roots, source coordinates, initialized frame state and paid debit before a
handoff. Refusal leaves the original instruction and budget available for
fallback; committed effects must not replay. Active and parked continuations
retain their exact executing generation and required artifact leases.

The shared static statepoint schema is a separate compiler-facing surface.
Its diagnostic evidence does not grant generated admission. The selected
integer product instead retains its original owned reconstruction packet,
completed-CLIF qualification and sealed finished-object proof.

The [native execution contract](../design/native/native-execution-contract.md),
[statepoint design](../design/native/native-statepoint-kernel.md), and
[reduction cost model](../design/scheduler/reduction-cost-model.md) own the
cross-crate root, continuation, effect and debit laws. The
[AOT design](../design/native/aot-compilation.md) owns conditional public AOT
work. Historical owning-term ABI tags remain recognizable for inspection and
stale-product rejection; they provide no callable runtime entry.

## Maintainer surface and limits

The direct exported compiler surface includes `JitError`, static artifact
emission and projection, static keys, and opt-in `NativeDiagnosticBatch`.
Runtime composition uses the native code-service factories. The default
`execution-word-jit` feature selects bounded ABI 2.2 execution;
`--no-default-features` keeps interpreter execution. The default-off
`scoped-term-control-jit` retains its independent default-off consumer.
The direct, default-off `scoped-transaction-jit` feature selects the separate
ABI 3.5 transaction candidate. Its generation-bound artifact contains a closed
entry, source body, and operation thunk. The loader admits it only with the
producer's verified object, exact source and layout commitments, and the
original callable generation. Generated arithmetic exchanges bounded Small
scalars with the scoped Dispatcher; canonical terms and effect ownership stay
in the runtime. The candidate is not forwarded through the public facade.
Real workload controls cover the client, server, callback, reply reference guard,
and naturally admitted ring loop, together with receive, pending-effect, and
collection continuations. The candidate remains subject to release performance
and full product qualification.
`unsafe-jit` remains inspection forwarding and supplies no generated execution
entry. No feature permits raw owner reconstruction or parallel BEAM semantics.

Bounded integer execution is partial region coverage. Broader generated
execution, native lifecycle, general same-pid reconstruction and original
workload performance recovery remain open. Source equality, successful object
emission and historical activation measurements do not establish those claims.

## Verification

`tests/selected_lowering.rs` and compiler/service unit tests exercise actual
selected object emission, ABI rejection, admission, reconstruction, generation
binding, capacity, cancellation, close and resource accounting. Private loader
tests cover malformed objects, post-map failure and isolated-child reclaim.
Feature-gated lifetime/publication tests and Loom models exercise their named
physical candidates without selecting them for production.

Execution regressions require real `.beam` fixtures, interpreter comparison,
pinned-OTP behavior, and evidence that the intended generated path ran. A
successful interpreter replay is insufficient native coverage. Run affected
crate tests and lints, then the integration checks required by the
[working loop](../process/loop.md).

## Selected integer producer and execution

Private integer object emission includes a three-context entry adapter
and its closed local call with ten scalar arguments and three context
pointers. Runtime, code and frame prefix headers are checked before body
fields are loaded; incompatible or missing contexts refuse without
reconstructing state. The selected ABI 2.2 layout uses fixed X/Y banks, a
bounded two-word parent bank and the four-word exit output. Exact product
and provider fingerprints, generation binding and a consumed RunLease remain
required before mapping can grant invocation.

### Retaining integer statepoints through code generation

The integer body draft's consuming `into_context_and_statepoints` seam validates
actual original Cranelift publication, reload, parent and debit receipts before
`ObjectModule::define_function` optimizes or legalizes their instruction IDs.
It moves the existing semantic member vector into the native-statepoint owned
packet, with canonical encoding checked on both sides of the ownership handoff.
The returned Context is the exact function to emit; the packet is retained
beside its resulting object. This avoids post-codegen validation against stale
instruction IDs and avoids deep-cloning semantic IR for retention.

The reconstruction digest includes complete ordered semantic members, current
locations and frame extents, exact paid phase, source-derived resume coordinates
and the parent return directory plus body-bank geometry. It does not identify
machine bytes or entry-context geometry; the final product must bind those
actual adapter and object facts separately. No product tag, invocation or
runtime debit permit is selected by this compiler-local seam.


### Prepared execution-word integer object producer

The private selected producer seals the original integer body and owned
statepoints before defining either machine function. Its prepared closure
contains the selected three-context entry and local ten-word body with one
local call edge. Both signatures explicitly select SystemV. The producer
recomputes reconstruction and actual entry-layout fingerprints, binds them in
the selected persistent key, and uses the existing bounded object emission,
closed relocation inspection and manifest construction paths. Legacy recipes
cannot consume these selected definitions.

The producer returns the object and its original owned packet together.
The service retains and charges that packet with its artifact; the producer
alone grants no runtime entry or generation authority.


The private production worker now consumes the exact selected prepared build
once and retains its original owned statepoint packet beside the safely loaded
text artifact. The existing loader remains the only map owner. Actual packet
payload and inline owner storage join P3 retained metadata before final store
admission and release together with the artifact. Source-only dedup is limited
to the deterministic lowest eligible integer entry per source, selected before
admission; no eligible region produces a typed interpreter bypass. This is
partial region coverage and does not claim whole-module native execution.

Safe physical loading accepts the selected integer product only with its
required key commitments, exact actual adapter requirements and recomputed
layout fingerprint. The manifest's selected graph and existing physical ELF
and relocation checks remain required before mapping. This admission creates
an owned sealed artifact; it grants no invocation or generation authority.

### Selected shared artifacts and exact generation binding contract

The following selected owner/view contract is present in the service. Broader
native lifecycle conversion retains its own qualification obligations.

A shared selected owner retains the original statepoint packet and sole safely
loaded text owner. Its physical accounting ends only after its final holder
releases both. Closing extracts all admitted bindings and products from the
store, then arms their reservation retirement outside the store lock. Idle
bindings retain exact native admission with a weak callable identity; only an
actual activation holds an ordinary callable-generation lease.

Paired services preallocate a bounded binding directory at the configured
entry ceiling and charge its actual requested payload once. Each distinct
exact generation retains one separately charged admission owner. The owner
may back multiple separately charged artifact views, each retaining its
exact artifact, packet, and definition; views do not merge distinct keys,
heads, or products. The first BindingOpen reserves owner and view metadata
before the one-shot code-server claim. Later opens reserve view metadata and
revalidate the retained admission against the exact callable, paired service,
and current or open-old route through the original code-server lock. Every
open binds its original semantic members to the activated module and commits
only after late generation and service-open checks. Exact activation matching
uses the code-server admission's matcher. There is no raw generation
comparison, lifecycle mirror, or idle callable activation owner.

Owner and view metadata have separate requested-byte accounting. Closing
extracts both from the directory under the service lock, then arms each
retirement outside that lock. A view retains its exact text and generation
owner across active or suspended execution. The owner's callable reference
stays weak, so an idle view does not delay soft purge. Revalidation is required
before attaching another view; identity matching alone does not reopen a
purging route. A bind that finds the directory full extracts the views whose
callable generation has no strong owner left, retires them the same way, and
retries once, so reloading and purging a module does not pin its old images or
exhaust the directory.

Rejection and failed final insertion drop unadmitted owners with retirement
unarmed, including rejection under the store lock. Building-entry rejection
cannot remove admitted artifacts. Current admitted removal occurs only through
close extraction; bindings removed while an artifact remains stored cannot be
its final holder. Closing preserves slot and byte reservations until every
extracted binding and artifact holder drops. Any future eviction must use the
same extraction and outside-lock retirement path. Requested owned payloads
are charged; allocator rounding and opaque standard-library Arc control
layout remain explicitly unavailable. This does not certify a compiler-wide
transient allocation peak or authorize invocation.

### Private resident execution bridge

The direct `execution-word-jit` feature selects the bounded ABI 2.2 capability
under ADR 0053. Broader native lifecycle and performance acceptance remain
open. Disabling default
features retains the original lifecycle-only factory and interpreter. Its fresh
per-VM factory constructs the original lifecycle owner and a weak executor
paired with that same service. Owned artifact hits bind without rebuilding a
compiler Context. Cold requests remain nonblocking and continue bytecode while
the existing worker prepares the canonical eligible head. Requests for an
already admitted source join the original owned row or reserve an existing
build waiter under the same store lock before compiler preparation. The
canonical head was qualified at first admission; subsequent entry binding
still checks the exact generation and sealed entry identity. Cold preparation
still recomputes actual BIF and helper fingerprints.

Direct integer execution borrows the dispatcher's original run lease and
qualified heap reader. The process owns its X/Y bank and typed parent records,
including opaque execution words carried only through sealed root roles.
Quiet budget expiry can refill in place. A real budget yield freezes the bank
under the original request and code lease; collection visits sealed live X/Y
and active parent Y0 words without publishing interpreter frames. Excluded
current cells are normalized before freezing. Frame observers, external calls,
exceptions and deoptimization materialize through the existing publisher.

The bridge independently checks packet source, current extent, parent return
actions and debit. Completed returns must name a retained Return instruction
and have no parked parents. Malformed publication and changed refusal are
protocol failures, never bytecode replay. Separate non-Direct modes retain
their existing run-capsule consumer and canonical published roots.

Top-level invocation uses the exact sealed role-seven entry and the actual
adapter prefix types. An admitted generated child call uses the matching
sealed role-eight body within its child binding and reader loan. Both
synchronous pointer loans end before publication.
The current bank admits at most 256 parent records, bounded by the packet's
hard maximum; capacity exhaustion deopts before pushing another parent. This
is conservative admission, not a measured memory or performance claim. The
selected semantic graph must become acyclic after deleting actual call/return
poll nodes. Native activation and acceptance still require the ADR 0053 safety,
BEAM and performance evidence.

The runtime composition factory is available in both direct backend builds.
With `execution-word-jit` it constructs the paired executor; without it the
same factory wraps the existing lifecycle-only service. Facades do not forward
this feature. Runtime identity obtains its activation feature fact from the
compiled backend, and the corpus diagnostic records it independently of the
historical `unsafe-jit` inspection feature. Neither feature observation nor an
empty initial reservation certifies runtime P3 storage or qualification.

Actual CLI boot-driver admission joins the same exact current callable lease
as ordinary published direct spawn before its private candidate becomes live.
The real native recursion and capacity-deoptimization laws exercise that entry
producer. A committed tail-cycle fixture additionally qualifies overflow
deoptimization through the original bytecode bignum operation; its host-private
entry is an internal execution law, not an exported OTP-call differential.

The focused resident reload law drives an original native reduction yield,
publishes the same BEAM source as a distinct callable generation, and uses
the committed purge driver through the scheduler's ordinary purge protocol.
It checks the retained old generation, soft-purge refusal while its invocation
lives, resumed exact Fibonacci result, and soft-purge success after return.
The companion hard-purge law keeps the actual service live while the real
purger retires the original old-code resident. It then closes the original
binding directory and checks that the exact binding has no surviving
continuation owner. Neither law claims physical text unmapping while another
same-source owner may retain the shared artifact.

Integer artifact preparation first completes canonical lowering and seals its
statepoints. Only eligible products compute the actual helper and BIF ABI
fingerprints before artifact dimensions and key construction. Rejected heads
retain their original lowering or statepoint refusal without hashing the full
ABI inventories. Supplied runtime fingerprints are still replaced by actual
producer facts for every eligible product; no negative cache is introduced.

Integer body preparation rejects a head outside the existing one-or-two
argument bound before constructing its recursion SCC. Passing heads retain
all original SCC, reachability, initialization and statepoint proofs. This
refusal does not inspect unsupported instructions before reachability is
known, so unreachable instructions retain their original treatment.

Native local-call nomination first asks the original weak executor whether
the open service retains the exact selected head entry and arity. Only that
sealed entry definition is ready, even when another eligible function belongs
to the same fused SCC. Missing products use the existing nonblocking source
request; pending and unsupported calls remain bytecode before scheduler
handoff. The probe borrows the actual BIF table for synchronous preparation,
retains no binding, and grants no invocation authority. The original scoped
consumer still performs exact generation binding and lease qualification.

The resident trace transition law begins with an actual generated reduction
yield, installs a call-count pattern through the pinned Erlang wrapper and
original process BIF, and observes the same VM code epoch advance. It requires
an actual generated interrupt exit followed by the exact bytecode Fibonacci
result and positive original call-count readback. The count depends on the
publication point; this law makes no deterministic midcall OTP count claim
and does not replace the existing profile differential oracle.

Cold local-call observation preserves the original compiler's eighth-call
threshold. `ActivatedExecutionModule` owns lock-free per-function, per-product
`AtomicU8` warmup counters and terminal-refusal sentinels, with a per-product
source-wide refusal mask. Cold probes observe these before acquiring
`NativeCodeService`'s store mutex: warming and terminally refused heads return
without that lock. Reaching the threshold enters the existing locked admission
path. Ready sealed entries bypass warmup; transient refusals remain retryable,
and a new activated generation starts fresh.

The service's row types, directory storage and physical accounting compile
only with the direct `execution-word-jit` feature; the opt-out lifecycle
composition allocates no service observation directory. The paired service
preadmits a fixed directory bounded by its existing entry ceiling. Rows retain
weak exact-generation identity, source, head, arity and threshold state for
admission and request outcomes. Each new observation miss checks at most 32 weak
generations from the directory's persistent cursor. A live full-directory miss
checks that same bounded slice for redundant integer observations whose
positive ownership remains in the artifact directory, then reclaims one such
row if present. Source and head refusals remain retained for sibling queries.
A saturated miss stays in bytecode and retries admission after its original
atomic warmup threshold; it never requires another threshold crossing. When a checked slice finds an expired generation, one stable pass
removes all currently expired rows and restores the sorted prefix. Directory
capacity or storage refusal leaves execution in bytecode. These rows grant no
eligibility, binding or invocation authority. A completed exhaustive
structural refusal, or an owned sealed artifact without this exact head,
records interpreter-only preparation policy for the observed generation.
Pending observations poll original source ownership without reserving another
waiter; a vanished failed build retries. Transient preparation, worker and
resource refusals remain retryable. Canonical preparation skips only the
provider's definite unsupported result and propagates all other refusals.
Their actual boxed payload is charged to the existing native control metadata
gate and dropped before release. Unsupported arities are refused before
observation or compiler work.

The resident major-GC ancestor law uses the committed generic apply sequence
so a heap-backed argument list remains live in ordinary caller Y slots across
native integer recursion. It submits the original selected major collection,
requires collection before the first post-request native resume, and checks
that the second ordinary apply reuses those roots to return both exact results.
The continuation contains scalar control and exact code owners; heap roots
stay in the interpreter's original inventory below the native frame base.

Cold observation lookup compares source, entry and arity before exact weak
callable identity. Existing rows do not scan generation expiry. A lookup miss
checks a bounded slice from the persistent cursor and advances it when all
checked generations remain live. Discovering expiry triggers one stable pass
that removes all currently dead rows; repeated full live misses remain bounded,
and successive misses eventually visit every row. This changes no row policy
or accounting. Term readiness checks the derived count of admitted scoped
entries first and returns when that authoritative directory is empty, including
when integer artifacts occupy the shared slot vector. With entries present, an
exact-generation `NoDefinitions` row skips head discovery. `Observing` alone is
not proof that no artifact exists: its weak row can expire and be recreated
while the service still owns the artifact, so other states retain the exact
head lookup. The count follows scoped entry admission and removal; canonical
artifact identity remains in the original source index and each binding
rechecks the exact artifact. Ready-entry lookup first requires the original
owned production packet and text, then uses the module's indexed function
lookup with exact entry-label offset and arity checks. Positive eligibility
still comes only from that retained text's selected entry definition.

The fixed cold directory retains a sorted occupied prefix by source, entry and
arity, followed by vacant slots. Known lookup binary-searches that key and
checks original weak generation only within its equal-key range. Admission
misses check the rotating expiry slice; when it finds expiry, one pass compacts
surviving rows in place before ordered insertion. Multiple live generations may
retain the same key. Request outcomes use the same lookup. The source-wide
cached `NoDefinitions` check applies only to Integer ABI 2.2; term observation
checks its exact head range. No allocation, capacity, accounting or eligibility
authority changes.

A historical bounded paired Mix screen for this cold-readiness path measured
median task-clock changes of -0.59% for rebuild and -1.01% for no-op.
These small lower measurements show no material regression, but no meaningful
speedup. They qualify only the bounded readiness change and do not qualify
native execution or default promotion.

The owning default selects the bounded ABI 2.2 execution bridge under
ADR 0053; broad performance and lifecycle acceptance remain open. Its capability
observation consults the original installed weak service, supported host target,
reserved directories, construction pairing and worker sender. Failed, closed
or absent services do not report an available execution tier. This observation
grants no invocation or generation authority.

The selected integer emitter bounds each arithmetic register operand by the
already qualified canonical small range. Exact admitted literals narrow only
that operation's interval; mathematically impossible lower or upper overflow
checks are omitted. Every remaining bound, reduction debit, interrupt poll,
parent capacity check and deopt publication stays in place. This consumes no
facts across control-flow edges and grants no additional source admission.
Guard-based subtraction elimination remains deferred because the current
selected semantic facts do not carry merged scalar range proofs.

Generated interrupt, yield and deopt publication blocks carry Cranelift cold
layout metadata. The hot arithmetic and poll paths retain their original
guards, debit and epoch observation; only block placement changes.

The selected scalar body also admits one call-free leaf with arity one or two.
Actual qualified reachability excludes all local and external calls before the
same emitter and packet verifier run. Existing scalar initialization, frame,
handler, arithmetic, uncharged-cycle, Return debit and interrupt restrictions
remain. The original source-only service selects its canonical eligible head;
this adds neither an alternate selector nor an imported native call edge.
Performance of per-call leaf handoff remains unqualified.

## Generated external scalar callers

An admitted acyclic scalar caller can publish Deopt before an ordinary external
call and retain inert control across its actual normal return. The compiler
publishes the complete bank with the external source unpaid and retains a
real successor interrupt publication/reload. The original dispatcher selects
that source's canonical entry debit and yield boundary, including saved-call
mode. Earlier native work remains in the published budget. External operations remain
bytecode dispatch; no imported machine call, fused callee or new exit code is
introduced. The first real consumer is `jit_callext_native_a:hot/1`.

The synchronous scalar projection bridge uses that same original entry policy
before accepting a leaf, argument-forwarding BIF or counter effect. Its body
uses the existing provider receipt independently. Insufficient budget,
projection refusal and arithmetic overflow leave the original unpaid source
for ordinary dispatch; they do not refund earlier native work. The existing
before-instruction receipt seals `None` for this debit, so replay cannot
consume a fabricated paid marker.

Before invocation the original lease preadmits Task custody and frame retirement
storage. After publication the backend drops its scratch banks. One shared
move-only control cell retains the original binding and request; the actual
interpreter frame retires it on unwind. Normal Return consumes that retirement
and requests reentry with actual X0 and restored live Y. Tail dispatch retires
caller control. Preparation/refusal retains ordinary bytecode semantics. This
source candidate has no accepted execution or performance qualification yet.

Fresh integer argument nomination declines through the original interpreter
lender before backend work when inputs are not Small. External control storage
is required only for packets whose sealed actions contain external obligations;
local recurrence resumes read that immutable packet fact without a site scan.
Return-value and publication qualification continue through their exact loans.

A complete canonical integer preparation that finds no definitions records that
negative observation in the existing bounded weak generation directory. Other
heads of that exact callable generation reuse the observation. This grants no
execution eligibility or callable ownership; reloads qualify independently.
Allocation, preparation, capacity and worker refusals remain retryable. An owned
product lacking one requested head remains an entry-specific observation.

Integer product preparation distinguishes immutable admission refusals from
retryable construction failures. Unsupported initialization, unproved term
roles, fixed proof-bound exhaustion and a retained tail frame decline the
closed product before emission. The canonical source scanner skips those
heads just as it skips unsupported instructions. Storage refusal remains an
allocation error, while inconsistent semantic facts remain a lowering error;
neither supplies a terminal negative observation. The existing weak-generation
source-wide no-definitions result is valid only after every head declines
with a definite unsupported result.

The selected continuation borrows the scheduler's original active quantum for
retained Yield resumes. It reuses its preadmitted scratch and exact binding,
performs the same typed interpreter loan and packet-verified publication, and
returns its control outcome before the original schedule-out. Cold entry and
external-caller return preparation keep the owned lease path. Both paths share
one invocation outcome consumer; neither retains a heap loan across a yield.
This removes duplicate same-quantum owner restoration, not required debit,
epoch polling, canonical root publication, or next-quantum admission.
Scoped bytecode, refusal and protocol-failure outcomes return their original
continuation for post-restoration retirement. The backend does not release its
final binding or artifact owner under the scheduler's active heap borrower.

The private term-control emitter carries exact source ordinal, original
StandardCost debit, and pre-effect poll operands into each scoped operation
call. Before codegen, its receipt check independently joins actual call
constants to bound source instructions and the owned plan. The branch seal
joins original source successors, ordered tuple read-span terminal edges, and
the plan-validated self-tail edge to the same function entry. Its helper borrows
the original interpreter scope. Generated Pending returns the original request
to the scheduler's ordinary Task settlement match without another Dispatcher
invocation.

The private general-term object emits a closed entry, clause body, and
operation thunk. Only the thunk calls the installed scoped operation pointer.
The entry consumes actual private Rust contexts through owning ABI offsets: a
header, helper pointer and original epoch reference; a header and exact plan
reference; and a header, original typed lender reference and source ordinal.
It checks an explicit distinct version and exact declared geometry before
loading body inputs. No termword banks or duplicate reduction state are added.
Budget and epoch stops remain distinct from original request, Return, deopt,
protocol and entry refusal. The frame borrows the original service-bearing
invocation scope. Cold preparation qualifies source instructions and actual
CLIF before submitting a sealed, immutable worker draft. The worker retains
that draft, the original lowered context and owned plan through exact key
construction, emission, inspection and manifest validation; it retains no
whole-module source clone or callable generation lease.
Physical admission requires the separately selected term product and actual
provider layout fingerprint; it grants no runtime invocation authority.
The original TextArtifact seals authenticated plan and layout commitments at
physical admission, included in its existing concrete owner accounting.
The private invocation bridge accepts this retained executable owner, compares
its immutable commitments with the original scope packet, and borrows its
exact selected definition. It accepts no arbitrary byte slice and decodes no
persistent key during a native quantum.

Original pending output and caught framework panic travel in the existing
native outcome until owner restoration. Scoped continuation retirement and
displaced-output retirement then use the original incident consumer. The
direct owning-crate feature remains default off. The real gen_server consumer
runs its callback through original send, selective receive, suspended wait,
heap collection, linked Rustler call, dictionary update and reply publication.
Independent interpreter and pinned OTP controls preserve the same result.
The source-bound operation counters check original message removal and call
debits; real resource final-owner retirement and external and max-heap kills
exercise terminal paths. The max-heap policy is installed after the observed
receive suspension so the unchanged logical limit applies to the intended
collection rather than an earlier argument-import collection.

The same consumer also calls an application-authored process-aware Rust
helper from the native callback. Its owned apply runs the committed BEAM child
on the original PID, retains dictionary and unread-mail state through receive
and collection, resumes its Rust continuation once, and returns through the
original native callback. Ordinary BEAM helpers hold setup and readback; the
native parent owns the actual process-aware call and final Return. Source Trim
uses the sealed original frame transfer and canonical interpreter dispatcher,
including physical retirement of discarded root slots. Repeated fresh-server
transactions also use the ordinary cold runtime factory. Natural pending
admission may run bytecode first; the retained source-bound observations
require eventual native callback returns, while each Rust child continuation
still resumes once. A nested helper's unpaid before-instruction deopt retires
its ended holder so the original native parent can restore from its existing
caller attachment. This does not promote the owning-crate feature or widen
the admitted instruction policy generally.

Pre-existing call tracing conservatively excludes native entry. Trace
installation and identical-byte reload after observed native receive suspension
invalidate native continuation admission; the original interpreter completes
the callback suffix. The trace consumer checks exact linked-call and return
events, with no native return or native suffix call debit. A scoped external
caller frame preadmits its own rootless attachment and never consumes a scalar
spare carrying an executable retirement hook. One source-specific caller
allocation refusal replays the original dictionary write after collection and
the linked callback. The unchanged resource transaction requires its previous
dictionary value, payload, empty mailbox and final-owner close, so repeated
committed writes or lost roots fail the actual consumer. Remaining admission
boundaries, resource-bound qualification and measured complete-consumer
performance remain required before product activation.

The original constant-size append loop releases an actual native-entered
quantum before completion, then allows an independently admitted sibling to
finish first. Its final list remains unchanged. Helper completions and charged
calls replayed by ordinary dispatch have separate receipts; together they
account for every original call and debit. An exact callsite probe independently
counts all append executions across both paths. No helper-only count stands in
for the complete effect count.

The ordinary-factory control submits repeated transactions through the public
runtime factory and its original cold worker. It requires actual source-bound
native returns and matching operation receipts, rather than treating a prebuilt
artifact as runtime readiness. The unchanged retained counter callback supplies
the multi-clause selection consumer. Its original Dispatcher chooses the
branch once; retained semantic actions and source ordinals validate the helper
result and emitted target.
The plan fingerprint brands this expanded result contract independently of
the unchanged helper signature and runtime ABI. No term comparison or atom
ordering is reproduced in generated code. Its ordinary-factory consumer checks
the unchanged result after repeated native returns. The transaction's explicit
receive and GC, together with the compound-key control, retain the pending
handoff proof. Independent interpreter execution uses the same original
fixture.
This qualifies the retained execution route, not its release cost or default
activation.

### Scoped product admission identity

The original bounded native directory admits each prepared scoped term product
under its complete canonical artifact digest. Source and head coordinates only
locate an existing admitted attempt; the sealed key and definition closure remain
artifact authority. Different term heads share the source without sharing an
artifact or generation binding. Integer preparation retains its existing
canonical source identity. Every binding join rechecks the exact selected
artifact as well as the original callable generation.

Pending observations poll the existing source, product and head attempt without
repeating preparation. Definitively unsupported term heads retain only their
exact weak generation observation; they do not reject other heads or the integer
product. Allocation, worker and storage refusals remain retryable. The feature-off
directory retains the original integer geometry and nomination behavior.
