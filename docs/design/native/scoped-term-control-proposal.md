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

## Bounded follow-on candidate: shared counter tail loop

This is a candidate for an explicit ADR 0054 amendment, not part of the
currently selected `ScopedTermControlAbi30` contract. ABI 2.0 remains closed
to terms. The current ABI 3.0 plan rejects open frames, `CallExt`, and backward
edges, and its invocation remains default-off. Do not change either contract
or promote that feature by implementation alone.

### Contract

Admit only the complete generated `subsys_counters:add_loop/2` region: its
zero-count return and nonzero self-tail loop. Recognize it from loaded
`CompilerExecutionIr`, source actions, initialized-register proof, and the
resolved BIF table entry, never from module or function name. The plan binds
the original entry/backedge and `K = 0` edge, two-slot frame allocation, Y0/Y1
moves, literal X1/X2 values, exact static `counters:add/3`, subtraction,
deallocation, and tail target. Skip only semantic-free compiler markers.
Prove no unmodeled branch, write, or effect enters the update interval or
separates the update from its original no-fail continuation. Resolve the
loaded BIF identity in the JIT; keep the generic statepoint crate BIF-free.
Each productive backedge stays inside this generated region instead of
escaping to interpreter call dispatch. Other uses of `counters:add/3` remain
interpreted.

Enter under the original `NativeLocalCallLoan`, process term scope, and
production `RunLease`. Test `K = 0` before qualifying or inspecting `Ref`; it
returns `ok` even for an invalid handle. For nonzero K, Y0 and Y1 are canonical
roots only while the ordinary two-slot frame is allocated. The selected BIF
receives X0/X1/X2 through checked `BifArgs` and the canonical BIF table route,
preserving validation, bounds checks, atomic update, `ok`, and exception
semantics. Ordinary deallocation removes the Y roots before `CallOnly`; X0/X1
carry Ref and the next count over the tail edge, and the next iteration
allocates a frame and saves them again. No native root bank, copied word, or
pointer survives the loan. The selected BIF remains the sole update owner.

Retain each original productive-iteration charge: one for `CallExt`, one for
the selected BIF body, and one for `CallOnly`; `GcBif2`, moves, allocation, and
deallocation cost zero. Do not hard-code the example's current BIF cost: use
the exact loaded `BifTable` entry and checked `BifArgs` from the original term
scope, then apply `P::COST_MULTIPLIER_NUMERATOR` and
`P::COST_MULTIPLIER_DENOMINATOR` exactly as the selected interpreter route
does. Charge `NativeCall` extra reductions once after selected dispatch, with
the same scaling. Preserve `GcBif2`'s current zero fixed arithmetic baseline
for `erlang:-/2`; do not substitute its ordinary call cost. Keep initial and
final charges and every original poll and epoch check at the call boundaries.

Preserve each call boundary's runtime hooks. `CallExt` retains selected-call
trace, ordered interception, and breakpoint dispatch. `CallOnly` retains local
call trace, breakpoint, save-calls, and callee admission. With no active hook,
the loop stays in this generated region. If a live hook requires ordinary
dispatch, exit at that exact source and paid phase: before the BIF for a
`CallExt` hook, or after the completed effect at the `CallOnly` continuation.
The latter must not replay the BIF. Before the BIF, only a nonzero Small count
other than `FIXNUM_MIN` qualifies. Any unsupported value or failed
qualification declines before the effect to the exact original source and
paid phase, never raises early. For nonzero K, invalid handles and indices
take the selected BIF's original pre-update exception path.

The `FIXNUM_MIN` decline preserves integer semantics: in pinned OTP 29.0.5,
`arith_instrs.tab` sends small-subtraction overflow to `BIF_sminus_2`, and
`erl_arith.c::erts_mixed_minus` builds a bignum with `small_to_big`. DREAM's
selected `erlang:-/2` path likewise builds a bignum when the small fast path
overflows. Ordinary fallback therefore executes this iteration's counter
update and subtraction once, with the subtraction producing a bignum. For an
admitted count the decrement stays Small. After the atomic update, any later
yield or epoch exit publishes canonical words, exact successor, and paid
phase after the subtraction; resume cannot revisit the completed BIF. Settle
terminal BIF results through the original exception path.

The ABI 3.0 fingerprints do not describe this frame, effect, or loop. ADR
0054 must select a distinct closed identity and plan/layout fingerprints
before source implementation. Keep integer ABI 2.0 and the current scoped-term
feature default-off. A changed ADR 0050 production route or any default
opening needs its corresponding coordinated amendment and realistic evidence;
this candidate alone grants no production promotion.

If selected, keep implementation ownership to these boundaries:

- `dreamvm-native-statepoint/src/term_control.rs` owns source-derived action
  recognition and sealed per-site obligations;
- `dreamvm-jit-cranelift/src/execution_word_lowering/term_control.rs`,
  `execution_word_lowering/term_invocation.rs`,
  `term_text_provider.rs`, and
  `native_code_service/execution_word_invocation.rs` own generated control,
  helper sites, packet production, and selected invocation;
- `dreamvm-interp/src/selected_native_term_control.rs` and the paired
  `selected_native_entry.rs` changes own original C1 roots, paid phases,
  canonical BIF invocation, and fallback; the selected BIF body in
  `dreamvm-bif-erlang/src/counters.rs` remains the sole update implementation;
- `dreamvm-native-code/src/product.rs`, `abi.rs`, `artifact.rs`, `manifest.rs`,
  and `text_artifact.rs`, plus
  `dreamvm-jit-cranelift/src/safe_artifact_loader.rs`, own exact product and
  object admission if its identity or encoded contract changes.

Use the existing counter fixture and pinned fixture workflow. Do not add a
benchmark-MFA route, selector, shadow owner, new unsafe authority, or
per-iteration interpreter escape. No runtime implementation is authorized
until the ADR amendment selects this contract.

### Draft amendment to ADR 0054 (not adopted)

The following text is for design review. ADR 0054 remains unchanged until the
owner accepts an amendment.

> **Proposed decision:** Select `ScopedTermControlCounterLoopAbi31` as the
> distinct closed product for this bounded qualification, persistent
> discriminator `4`, ABI `3.1`. Keep `ExecutionWordIntegerAbi20` unchanged.
> Keep ABI 3.0's encoding and assigned meaning unchanged; it cannot qualify
> this counter-loop plan and must not be retagged as ABI 3.1. ABI 3.1 consumes
> only a source-derived complete counter loop plan under the original C1 term
> and root lender; it adds no term bank, heap, generation, or execution
> authority. Build it only behind the existing direct default-off
> `scoped-term-control-jit` feature. Add no feature, runtime selector, or
> shadow path, and do not enable the feature or promote production execution.
>
> Its plan fingerprint uses the distinct domain
> `DREAM.term-control.counter-loop.plan.v1` followed by a zero byte. It binds
> the loaded semantic execution, certified zero and nonzero edges, two-slot
> frame lifetime, canonical Y0/Y1 roles, exact `counters:add/3` BIF identity
> and selected implementation fingerprint, ordered source actions, loop
> target, debit and poll phases, and post-effect resume successor. Its layout
> fingerprint binds the actual ABI prefixes, helper signature, original
> lender, canonical frame transition, and operation outcome meanings. Artifact
> admission requires exact product, plan, and layout equality.
>
> The zero-count clause returns `ok` before inspecting or validating `Ref`.
> For nonzero counts, the selected BIF validates the handle and index and
> performs the sole atomic effect. The bounded generated path admits only a
> nonzero Small countdown other than `FIXNUM_MIN`; unsupported values or
> failed qualification decline to the interpreter at the exact original
> source and paid phase. In particular, `FIXNUM_MIN - 1` is a bignum, not an
> arithmetic exception. The ordinary interpreter performs `counters:add`
> once, then the original subtraction builds that bignum.
>
> Each productive loop iteration retains the original `CallExt`, selected
> BIF-body, and `CallOnly` charges and their required polls. The selected BIF
> debit comes from its exact loaded `BifTable` entry and checked `BifArgs`;
> apply `P::COST_MULTIPLIER_NUMERATOR` and
> `P::COST_MULTIPLIER_DENOMINATOR`, then charge `NativeCall` extra reductions
> once after dispatch with the same scaling. Preserve `GcBif2`'s zero fixed
> arithmetic baseline for `erlang:-/2`. `CallExt` keeps selected-call trace,
> ordered interception, and breakpoint dispatch. `CallOnly` keeps local-call
> trace, breakpoint, save-calls, and callee admission. A live hook exits to
> ordinary dispatch at its exact source and paid phase; a post-effect exit
> cannot replay the BIF. Canonical Y roots
> exist only during each allocated frame. Ordinary deallocation removes them;
> X0/X1 carry the reference and next count across the tail edge, and the next
> frame saves those values again. For admitted counts, the decrement stays in
> the Small range, so the update is not followed by arithmetic failure before
> the tail transfer. A later required poll or epoch exit publishes the exact
> successor and paid phase, and cannot repeat the update.
>
> This amendment selects a default-off qualification target only. It grants
> no production promotion. Keep invocation in the existing private audited
> bridge, require the original C1/C3 owners and production `RunLease`, exact
> fallback and no-replay proofs, pinned-OTP behavior, integrated checks, and
> paired realistic performance evidence. Any default change requires a
> separate evidence-backed decision under ADR 0009 and corresponding
> amendments to other governing ADRs.
