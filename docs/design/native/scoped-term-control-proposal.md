# Scoped native term-control regions

Status: Selected contract under ADR 0054; actual combined-fixture invocation
qualified, production promotion pending.
Documentation effect: maintainer execution and reconstruction contract.

## Region boundary

ADR 0053 selects a closed Small-only product. Its arity, X2/Y1 banks,
literal restrictions and no-helper object graph cannot express compiler
type-lattice functions. Enlarging those banks alone would not make maps,
tuple records or semantic comparisons executable.
[ADR 0054](../../decisions/0054-scoped-term-control-native-product.md) selects
the distinct product and complete boundary described here. It does not qualify
runtime invocation or performance acceptance.

The first target is generated tuple/type dispatch coupled to canonical map
lookup and update in one original scheduled execution loan. There is no
performance attribution yet. Existing compiler return traces identify
`beam_types` and `beam_ssa_type`; the distributed leaf profile does not prove
that this boundary explains the rebuild gap.

The code server remains the generation authority, the service remains the
artifact and binding owner, and the resident Store remains the process and
RunLease authority. A generated block chooses control flow. It does not
acquire a heap, collect, resolve a generation or execute a BIF independently.

## Rejected mixed scalar and CallExt region

[ADR 0055](../../decisions/0055-mixed-scalar-canonical-callext-regions.md)
rejects the separate ABI 3.3 experiment because it is slower on the complete
counter row.
The real wrapper qualifies cold generated entry, canonical frames, exact
results and budget retirement. The combined feature nevertheless regresses
whole-command counter CPU. Its implementation is deleted; the rejected
ADR and [performance record](../../perf/runs/c1-c3-broader-runtime-2026-10-11.md#mixed-counter-loop-first-cpu-screen-2026-10-12)
retain the contract, evidence and attribution limits.

The separately qualified immutable argument-reader loan remains in canonical
BIF execution. It spans the original cost and body callbacks, ends before
settlement or mutation, and introduces no second owner. Another native loop
proposal must remove repeated complete-operation qualification and scalar
interpreter crossings before extending coverage. ABI 3.0 below retains its
existing default-off contract; rejection of ABI 3.3 grants it no promotion.
The complete-loop candidate was evaluated separately under
[ADR 0056](../../decisions/0056-complete-borrowed-native-loops.md), behind the
direct default-off `borrowed-loop-jit` feature. It did not activate this ABI
3.0 experiment. It cut whole-command CPU by 14.84% at +S1 and 23.28% at +S4 but was
rejected under a since-removed 20 percent rule. Its source and feature have been
deleted; the [screen record](../../perf/runs/c1-c3-broader-runtime-2026-10-11.md#complete-borrowed-loop-candidate-screen-2026-10-12)
preserves the result. This does not qualify the ABI 3.0 experiment for
promotion.

## BIF prepared-effect loop evaluation

[ADR 0057](../../decisions/0057-prepared-bif-effects-in-native-loops.md) is a
accepted, unimplemented default-off evaluation. It reuses the scalar integer lowerer for a
source-derived loop and lets the selected BIF prepare a private, non-Send
typed effect capability under the original process and canonical roots. One
local callout per original `CallExt` invokes the BIF-owned operation after the
original dispatcher has completed routing and the source debit and poll have
passed. The original BIF cost is still charged per call. The ordinary
postlude, result installation, root inventory, and owner settlement remain
canonical.

The capability carries no term or register word. Its resource `Arc` does not
count as a GC root. The source plan must derive the actual X/Y Ref and result
roles from the pinned instructions and prove continuous liveness of the
payload-bearing canonical Ref through allocation, deallocation, and tail
transfer. Drop the capability while that Ref is still rooted, before any
yield, collection, fallback, or loss of its last certified root. The evaluation
authorizes only the private feature-gated bridge in that ADR. Implementation
must pass the semantic laws and measured counter gate before promotion.

## Entry and helper ABI

ADR 0054 assigns the distinct product discriminator, ABI version, source plan
encoding and concrete layout contract. The producer must derive its layout
digest from those actual inputs. Integer ABI 2.0 and its exits retain their
existing meaning.

The proposed entry uses System V on the initially supported Linux x86-64
target:

```text
entry(runtime_context*, code_context*, frame_context*) -> u32
operation(runtime_context*, code_context*, frame_context*, site_ordinal:u32,
          opcode_debit:u32, poll_before_operation:u32) -> u32
```

Every context has the existing checked ABI header. Layout offsets come from
the actual owning Rust types. The entry's exit values distinguish completed
Return, reduction Yield, epoch Interrupt, before-instruction Deopt, entry
Refused and original pending semantic operation. The operation result
distinguishes completed successor, pending original operation and terminal
failure. These are separate enums; an operation result is not an entry exit.
Their exact numbers and meanings enter the layout digest before publication.

The debit and poll operands are constants from the emitted source plan. The
original scoped lender checks them against the sealed site and actual runtime
cost model before effects. They are observations to qualify, not permission
to change the budget or omit an interrupt observation. The poll operand has
only the boolean encodings zero and one.

The runtime context contains the original interrupt word and one scoped
canonical operation function pointer. The function pointer is installed only
by the owning runtime bridge, not read from bytecode or supplied by a caller.
The code context binds the original packet and activated generation. The
frame context contains the original scoped invocation handle and source
selector. Register extents and reductions stay in the original lender. It
exports no ExecutionWord bank to generated code. The existing NativeIntegerSlot
and integer scratch remain Small/Nil/NonValue only. There is no private duplicate term bank or
native parent stack.

The helper receives no raw argument words or destination addresses. Its site
ordinal selects a sealed operation obligation: original instruction,
operand coordinates, destination, fail/success edges, frame shape and paid
phase. It freshly checks that obligation and invokes the existing canonical
operation under the original Dispatcher/ProcessTermContext lender. A helper
cannot name an arbitrary BIF or bypass its option or argument validation.
No Rust panic may unwind through generated code; the bridge contains it and
returns an original terminal failure before any subsequent generated opcode.

The loaded object remains closed: the entry directly calls its own local body,
which directly calls its local operation thunk. That thunk performs the
runtime-context indirect helper call. ADR 0054 governs this distinct helper
meaning at the loader, descriptor, statepoint and invocation boundary. The
implementation must qualify the complete source and lifetime join before
activation. New unsafe invocation stays private behind the owning default-off
feature until its correctness and measurement requirements pass.

## One canonical word and root lender

Before entry, reserve every destination and frame/control extent fallibly.
The existing must-initialized proof qualifies loads and moves at every CFG
join. Only initialized canonical ExecutionWords may be copied. Dead slots
receive their original canonical Nil/NonValue transitions. Generated code
does not decode heap layouts, synthesize atoms or fabricate term words.

Tuple arity/tag tests and projection initially use the same scoped operation
callback as map operations. Later direct lowering requires actual canonical
layout authority and separate evidence; it is not a prerequisite for the
first complete boundary. Literal reads use the original activated module's
literal qualification, not a private native literal owner.

The canonical X/Y slots remain the sole term storage. Every general-word read,
move, tuple projection and publication runs through operand loci under the
original Rust lender. Generated code receives only scalar operation outcomes,
such as a type-test result or sealed successor, never compound words. Helpers
can consume an exact ordered straight-line move obligation before a tuple or
map operation; they cannot infer a new liveness or instruction boundary.

Fitting, nonmoving operations return before generated execution resumes.
A capacity or semantic-work miss exits generated code with the original
holder still inventoried. Only then may the existing kernel admit complete
roots, collect or suspend. The opaque lender handle cannot outlive the
callback scope, grant another mutable owner or be retained by generated text.

Normal and tail calls initially leave the region through original call
dispatch. Existing ReturnFrames, catch state, Y roots and external-caller
attachments own their usual continuation. A native control attachment is
rootless and inert, binds the exact packet site, and resumes only after the
original continuation commits. No hidden X values survive BEAM call clobber.
An exception retires that attachment through the existing unwind path.

## Source, debit and suspension

Generated instructions retain the same standard debit and required interrupt
observations as their bytecode counterparts. Each operation obligation binds
its debit phase. A helper is entered only after the packet-prescribed debit;
it receives the actual remaining reductions through the frame context.
Its canonical semantic driver charges additional work once.

Compound map keys use the original resumable equality, ordering and hashing
workspace. A comparison-work slice or required resident semantic-root
admission is a pending original operation even when physical capacity fits.
It preserves that exact workspace, selected operands, cursor and receipt in
the inventoried holder. Native control cannot substitute identity comparison,
restart the key operation, or turn semantic suspension into an allocation miss.

On fitting completion the helper publishes destination and successor once,
then returns that sealed successor to generated control. On a miss it retains
the original prepared action or receipt, exact instruction source, current
roots and deferred debit. The outer native exit moves that original request
to the existing kernel consumer. It must not recreate the operation or replay
a completed comparison, map point, side effect or fee.

The kernel settles under the same resident owner. On continuation, a fresh
runtime loan reloads canonical slots and the exact successor. An epoch change
deopts to ordinary bytecode after qualified publication, retaining the exact
paid phase. Return, handler unwind, purge, shutdown and preparation refusal
reuse the original retirement rules. Provider/binding retirement occurs only
after the active borrower has restored its owner.

## First complete producer and consumer

### Generated work, not an opcode forwarding loop

Do not implement the callback as a generic execute-bytecode-step function.
The compiler emits the clause CFG, scalar comparisons of returned family,
arity and tag classifications, branch destinations and reduction/epoch polls.
An exact block obligation groups its ordered canonical register moves and
read projections. The runtime executes that typed obligation directly through
the existing owning primitives, not by redispatching the original opcode.
Its intermediate fail edges and debit receipts remain individually described
in the packet; grouping cannot skip a fault or reorder an aliased write.
At every original required poll, failure or interruption, publish the exact
current source and paid phase, with all earlier destination writes already
canonical and no later write performed. Debit each primitive at its original
locus, never charge a whole group upfront. A grouped helper is not an
indivisible scheduling quantum.

For the first map/tuple region, one read helper opens the original immutable
semantic source and classifies the map, performs its dynamic-key membership
read, and classifies/projects the selected tuple under that same source loan
where the canonical source API permits it. It returns a scalar branch outcome
and publishes only the original instruction destinations. The generated CFG
chooses the next clause or update. A fitting write helper uses original map
update preparation and commit, dropping immutable source loans before mutable
handoff. It then returns directly to generated control in the same outer
execution loan. Read preparation and write commit cannot share a source guard
across mutation merely because they share an outer lender.
The selected tuple must first have its original selected-result root and
backing qualification. A source-map loan alone cannot qualify an externally
backed or materialized selection. If selection needs import or root admission,
retain the original selection custody and exit before projecting that tuple.

Before returning pending progress, the helper seats the original inventoried
holder and transfers its exact move-only request to the outer consumer. The
site ordinal identifies the operation but cannot remint a request, replace its
nonce or recreate the selected operands after suspension.

Canonical map hashing/comparison, tuple field projection, tuple construction
and map commit remain runtime primitives. They retain exact compound-key
continuations. This removes bytecode opcode dispatch and scheduler handoff
between fitting operations, and can share source qualification across adjacent
immutable projections. It does not eliminate semantic traversal or map copy.
If the implementation instead opens a fresh operation/owner boundary for
each guard or move, it has not implemented the intended region contract.
The first fixture and actual compiler workload must measure the complete cut;
no speedup follows from the ABI design alone.

Use the existing real `map_ops_test` fixture's `get_key/2`, `assoc_key/3` and
`assoc_guarded/3`, `exact_key/3` and `get_pair_guarded/4` contracts as the
spine. Add one combined exported function
to that same fixture, with this semantic shape, and regenerate through the
pinned provenance workflow:

```erlang
term_control(Map, Key) when is_map(Map) ->
    case Map of
        #{Key := {type, Value}} -> Map#{Key := {updated, Value}};
        #{} -> Map#{Key => {inserted, none}}
    end.
```

Its actual loaded IR decides the admitted region. Tuple construction uses
the existing canonical fitting constructor through an obligation, just as
tuple projection uses the canonical source loan. The function accepts
heap-backed terms and returns a map; a Small-only leaf cannot establish this
contract. This shape covers the map-pattern fallthrough and aliasing that the
recent tail-map regression exposed, without changing map-BIF return semantics.
The distinct result tags require observable mutations on both branches; the
exact arm cannot disappear as a reconstruction of the original value.

The first implementation includes selection, full ordered packet obligations,
object/helper thunk emission, exact key and descriptor admission, original
binding, scheduled entry, fitting completion, capacity fallback and a real
yield/resume. It does not stop at an unused helper schema. Existing map
differentials supply missing-key, badmap, exact key equality and alias cases;
existing forced-collection laws supply moving fallback. A source-qualified
runtime assertion must establish that the generated region actually runs.

Owning changes are coupled: native-statepoint owns generic term site evidence;
JIT owns emitter and packet consumer; interp owns the original operation
continuation and canonical banks; sched owns the scoped helper lender and
post-borrow retirement; native-code owns exact product/object admission.
Term/GC retain their existing writers and root inventories.

Reuse the integer service, loader, generation pairing and retained quantum
lender. Keep the integer product separately exact while it has active
consumers. Do not delete its proven scalar emitter during the first generic
cut. Once the new product actually subsumes that emitter with equal source,
debit, root, lifetime and performance qualification, remove the duplicate
entry/packet specialization directly rather than keep a runtime selector.

## Rejected counter-loop extension

The 2026 ABI 3.1 extension to generate the `subsys_counters:add_loop/2`
region was removed. Its bounded whole-row evaluation did not show a useful
performance gain, so the product, lender and invocation are no longer current
runtime behavior. The ordinary interpreter `CallExt` path for
`counters:add/3` is independent of that extension and is documented with the
interpreter contract. The maintained benchmark still exercises the same
`add_loop/2` source; only its ABI31-only `add_loop_entry/2` helper was removed.
