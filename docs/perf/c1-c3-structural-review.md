# Why C1/C3 has not recovered performance

Research date: 2026-10-11.
Documentation effect: maintainer research and implementation priorities.

## Judgment

C1/C3 removes real representation and ownership ceilings, but its current
consumers introduce or retain expensive operation boundaries. Compact storage
does not bound the work performed around each stored word. The leading
hypotheses concern how execution uses the selected owners: admission, semantic
access, construction, message publication and native continuation.

There is now direct evidence of an additional structural problem in the term
JIT experiment: cold-entry admission performs substantial directory work on
the compiler workload. Its worst refusal path can repeat indefinitely without
making an unsupported head cheaper to bypass. More generated coverage can
increase this cost before any generated instruction executes.

The ordinary runtime has a separate, larger recovery problem. Its compiler and
message gaps survive many useful corrections. Current source contains work
proportional to existing heap contents, cold descriptors, vacant capacity or
general operation state around small successful operations. Some of that work
is avoidable preparation; some is the selected copying and lifetime model.
Their current aggregate costs still need separation.

The evidence supports changing these operation interfaces where necessary.
It does not establish that more opcode coverage, another fitting writer, or
smaller control objects will recover the basket. It also does not establish
that the single-authority architecture is intrinsically uncompetitive.

The assumption to revise is that replacing owning values with compact words
would preserve the predecessor's inexpensive operation paths automatically.
The migration also replaces shared backing with receiver copies, reusable
ordering state with operation-local schedules in some comparisons, and direct
reads/builds with transactional protocols. Those changes can add structural
CPU costs even as the ownership model improves. Recovery needs an inexpensive
common operation by construction, with broader custody established when the
operation actually needs growth, effects or suspension.

This review makes no runtime changes and selects no replacement implementation.
The [performance status](status.md) remains the measured standing, and the
[current-runtime record](runs/c1-c3-current-runtime-2026-10-09.md) preserves
the qualified campaigns. The existing continuation plan already permits
revisiting [native coverage and execution policy](../plans/runtime-architecture-continuation.md#broader-native-coverage).

## Comparison boundary

The subsequent [broader runtime measurements](runs/c1-c3-broader-runtime-2026-10-11.md)
extend this review beyond compiler and message work. The full authored ETF
roundtrip is about 56.8 times the historical product's raw task time and
contains no maps. This selects conversion, installation and compound equality
for current caller attribution; it does not yet isolate their contributions.

"Ordinary default" means the current C1/C3 runtime with its bounded integer
JIT. "Term experiment" means the same source with only the direct,
default-off `dreamvm-jit-cranelift/scoped-term-control-jit` feature added.
The experiment extends generated control around canonical term operations;
it does not replace the default JIT or the heap authority.

The historical source is the revision associated with the full v0.8 benchmark
baseline, paired with its recorded erly revision. Its reconstructed default
retains the previous collector, term representation, jemalloc and JIT. The
archived interpreter source matches that revision's Git blob. This is a useful
product comparator, but it changes several architectural components together.
Its bare command runtime embeds older OTP and Elixir versions. The historical
Mix campaign explicitly uses the same external OTP 29.0.5 and Elixir 1.20.3
roots as the current campaign. Historical Mix is an earlier qualified campaign,
not a newly interleaved old/current measurement.

All current rows below use one frozen ordinary release. The command campaign
interleaves current, experimental, historical and pinned-OTP executables on
CPU 2 with one scheduler. Mix campaigns pair each DREAM executable with OTP
and run the two DREAM campaigns serially. Command times include startup.

| Workload | Pre-arc default s | Ordinary default s | OTP s | Recovery ceiling s | Current / ceiling |
| --- | ---: | ---: | ---: | ---: | ---: |
| Fib 35 | 0.099 | 0.223 | 0.139 | 0.139 | 1.60 |
| Mutual recursion | 0.067 | 0.153 | 0.101 | 0.101 | 1.51 |
| Tail chain | 0.157 | 0.241 | 0.191 | 0.191 | 1.26 |
| Ring | 0.160 | 1.005 | 0.110 | 0.160 | 6.28 |
| Gen_server | 0.204 | 1.271 | 0.099 | 0.204 | 6.23 |
| Mix app rebuild | 4.539 | 43.246 | 0.358 | 4.539 | 9.53 |
| Mix no-op | 1.078 | 4.807 | 0.227 | 1.078 | 4.46 |

The recovery ceiling is the slower of the qualified historical and OTP
references. Meeting it would recover this user's minimum objective; the
standing representative OTP parity objective remains separate. Every row
still misses its ceiling. Rebuild needs about an 89.5 percent time reduction,
ring and gen_server about 84 percent. Small leaf wins cannot close those gaps.

The accepted authority-closeout interpreter measured 68.801 seconds for Mix
rebuild and 3.123 seconds for ring. Subsequent cuts reach 43.246 and 1.005.
Those campaign comparisons demonstrate substantial recovery without isolating
individual changes. Integer JIT restoration also removes most of the earlier
interpreted recursion cost. The remaining problem is that these improvements
have not yet reached the preceding product's efficiency.

## Which structural benefits have reached consumers?

| Change | Benefit actually delivered | Missing performance consequence |
| --- | --- | --- |
| Copyable 64-bit execution words | Register, root and resident storage no longer owns a graph through each value | Semantic consumers still qualify sources and assemble general operation state around word access |
| One coallocated B5 process heap | One physical owner, compact storage and exact object-start metadata | Some small builds/imports still reconstruct directories, scan spare capacity or replace existing contents |
| One typed root authority | Moving installation and collection enumerate the actual holders consistently | Fitting publication still sometimes copies root lists or prepares machinery needed chiefly by moving/suspending outcomes |
| C3 ResidentStore and RunLease | One resident, membership and mutable execution owner | Local operation APIs still perform discovery, preadmission, restoration and general terminal preparation |
| Per-artifact native ownership | Bounded VM-local text/binding lifetime with exact generation custody | Hot admission and invocation can repeatedly perform service lookup and static qualification |
| Scoped term-control execution | Actual generated invocation uses the original term, root and semantic consumers | Most semantic work remains in Rust helpers, calls end the region, and admission itself regresses |

These are distinct outcomes. [ADR 0051](../decisions/0051-production-before-reversible-policy.md)
explicitly selects conservative first production implementations and leaves
reversible policy to continuation. File 02's correctness and deletion
acceptance therefore supplies a usable ownership base. It supplies no proof
that these consumers have the required CPU cost.

## New evidence: term admission is expensive before native execution

One additional diagnostic campaign uses the already frozen default and term
executables through the unchanged Mix harness. Each product runs one complete
rebuild/no-op pair, serially, on CPU 2 with one scheduler and no builds.
User-cycle sampling is 99 Hz. Existing artifact-set and no-op preservation
checks pass. Each profile reports zero lost samples.

These are symbol self shares of sampled user cycles, not inclusive caller
shares, execution counts or predicted wall-time savings:

| Sampled leaf | Default rebuild | Term rebuild | Default no-op | Term no-op |
| --- | ---: | ---: | ---: | ---: |
| `observe_cold_product_entry` | Below displayed 0.7% threshold | 36.65% | Below displayed 0.4% threshold | 15.53% |
| `term_entry_ready` | Absent | 5.01% | Absent | 4.66% |
| Scheduler-thread origin-index admission | 1.87% | 5.04% | 1.52% | 3.28% |
| Scheduler-thread origin-index removal | 2.03% | 4.54% | 1.30% | 4.62% |
| Heap-word rewriting | 6.84% | 2.57% | 4.98% | 2.98% |

The two admission leaves account for about 41.7 percent of the term rebuild's
sampled CPU and 20.2 percent of its no-op CPU. No-op profiles contain only
469 and 741 samples; their small differences are not precise attribution.
Changed percentages have changed denominators: the smaller term-feature
rewriting share does not demonstrate cheaper heap operations.

Disassembly annotation further distinguishes two mechanisms:

- In `observe_cold_product_entry`, 87.45 percent of that function's local
  sampled event period concentrates inside cold-row expiry compaction. After
  an exact observation miss, this loop takes each row, checks whether its
  generation remains alive and restores live rows. Its whole-directory
  artifact search is another, smaller block.
- In `term_entry_ready`, 88.64 percent of the local period concentrates at
  the artifact-directory slot comparison. That miss search walks the fixed
  directory even when slots are empty.

The source explains a particularly bad cold-observation refusal. Both
directories have 2,048 slots in the production envelope. If compaction finds
all cold rows live, it returns false without recording the new head. A later
nomination of that head can repeat the complete pruning operation. Term
probing also precedes the integer path's cheap arity/Small refusal, and term
negative results are scoped to heads rather than rejecting an entire source.
This expands the work and identity population presented to the directory.

The profile establishes execution in the compaction block. It does not prove
full occupancy, name the repeatedly missed heads, or distinguish saturation
from other sources of observation misses. Concentration at one stack store is
not a proof that that instruction's alignment is the underlying problem.
The structural problem is repeated directory maintenance on nomination misses.

The same-source timing loss is 43.246 to 120.848 seconds for rebuild, 4.807 to
7.609 for no-op, and 1.271 to 1.622 for gen_server. This admission evidence
explains a substantial actor in the experiment's regression. It does not
account for all of the loss. Matching the default requires a 64.2 percent
rebuild time reduction; removing two sampled self leaves is not such a
wall-time prediction.

Sources: [`NativeCodeService`](../../crates/dreamvm-jit-cranelift/src/native_code_service.rs)
(`find_term_head`, `term_entry_ready`, `observe_cold_product_entry`),
[`selected_native_local_call_entry`](../../crates/dreamvm-interp/src/selected_native_entry.rs),
and [`VmNativeTextLimits::production`](../../crates/dreamvm-native-code/src/vm_text_plan.rs).

## Prioritized findings and follow-on investigations

Priority expresses the next engineering decision, rather than a predicted
percentage of the entire recovery goal.

| Priority | Finding | Evidence strength | Next decision |
| --- | --- | --- | --- |
| P0 | Term admission repeatedly maintains bounded directories on the call path | Current sampled CPU, annotation and source | Make nonadmission cheap before investing in broader generated coverage |
| P1 | Ordinary C1 construction/import can do work proportional to existing owner state | Current rewriting samples, source and historical intervention | Identify the current compiler operations that select replacement or broad import preparation |
| P1 | Structural map comparison rebuilds ordering schedules that the predecessor could share | Source-proven algorithm difference; current frequency unknown | Determine whether repeated nonidentical Hybrid-map comparisons are material compiler work |
| P1 | Canonical compound semantics still use general resumable operation interfaces | Source and earlier caller profiles; current cost split incomplete | Separate useful semantic traversal from qualification, preparation and actual service escapes |
| P2 | Generated term regions may remove too little work between expensive boundaries | Source-proven region restrictions; profitability unmeasured | Establish a useful region after admission cost is removed |
| P2 | Messaging replaces cheap sharing with copying plus staged publication | Source, historical JIT-off controls and current large gap | Separate required copying from generic graph reconstruction and lifecycle preparation |
| P3 | Allocation observation and dynamic runtime context amplify temporary work | Current allocator samples and bounded provider qualification | Attribute compiler allocations to their producers before tuning bookkeeping |
| P3 | Fused integer execution still pays entry/publication and command startup | Existing native execution evidence and current command gaps | Separate body, yield/return publication and startup costs |
| Later | Useful scaling and the wider basket remain unqualified on this product | Current coverage limits | Address after understanding one-scheduler work; retain them as acceptance obligations |

### P0: cold admission needs an inexpensive refusal contract

Exact artifact identity, generation checks, bounded resource use and build
terminal custody are required. Neither a full artifact search nor expiry
compaction on every untracked call is required by those contracts.

**Question:** Why do frequently nominated heads miss their observation row,
and can refusal become stable and cheap within the existing service? First
distinguish full-directory refusal, generation mismatch and genuinely new
heads. Use a bounded observation of these existing branches, not an inventory
of all modules or another compiler census. The annotation already identifies
the expensive block; another broad hotspot hunt adds little.

**Likely design consequence:** move directory reclamation away from repeated
hot refusal, preserve cheap exact negative/ready lookup, and keep the complete
canonical artifact and activation check at positive admission. A secondary
lookup aid must remain derived from the existing owner. Increasing the slot
limit merely delays the same behavior and makes full scans larger.

**Stop condition:** after one bounded correction, rerun the affected Mix and
gen_server comparisons on frozen source. Stop expanding this product if the
large regression remains unexplained. Do not interpret recovery to the default
as evidence that its generated regions are profitable.

### P1: construction and import lack a uniform inexpensive success path

The predecessor constructs ordinary cons/tuple values and shares already
owned results. Current construction plans shape, storage, aliases, accounting
and publication. Fitting cons, tuple, Float and supported imported tuple/cons
results now append without relocation. Those corrections are real.

Other paths still have broader cost:

- `LiveB5Source::open` reconstructs and allocates the complete cold-record
  directory. Import/replacement callers use it. Ordinary fitting term-tail
  construction and lexical readers use `open_region_set_detach`, which avoids
  that reconstruction.
- Single Fragment import checks every unused young-capacity slot before
  append selection and copies the retained root vector. Fitting append avoids
  moving the owner, but its preparation can still depend on owner capacity.
- Unsupported output shapes can select replacement even when capacity fits.
  Replacement initializes storage, rewrites existing words and validates
  combined retained/exported reachability. Its work depends on existing owner
  contents, not only the new result.
- Replacement/collection reachability initializes marks proportional to
  young, old and cold extents and reserves traversal storage. Eligible
  nonmoving single and multi imports do not universally pay that traversal.

This exposes a potential algorithmic ceiling: repeated small results can
trigger repeated work over an increasingly large owner. Compact words reduce
the bytes of that work; they do not remove its dependence on existing state.
Actual application admission and GC behavior determine how often it occurs.

The current rebuild profile has 6.84 percent self samples in word rewriting.
An older caller profile had 26.97 percent, before later append/Float cuts.
That historical percentage must not be used as current dominance. The combined
Float/send/trace correction reduced rebuild by 30.94 percent against its
preceding campaign; it did not isolate Float's contribution. The recent
stable-merge correction established no useful compiler gain.

**Question:** Which current compiler MFAs produce replacement, cold-directory
reconstruction, spare-capacity scans and imported-result staging? Obtain one
current caller attribution of the existing workload, with useful unwind
information. Classify the substantial callers by their actual refusal or
output boundary. Distinguish real growth from physically fitting unsupported
shapes, and required graph copying from metadata preparation.

**Likely design consequence:** a qualified nonmoving result should have work
related primarily to its new/touched objects. Full owner/root reconstruction
belongs where relocation or suspension actually requires it. If the
coallocated layout forces substantial existing-state work during otherwise
ordinary fitting writes, revisit that layout within the sole-owner contract.

**Stop condition:** do not add another fitting recipe unless its real caller
accounts for material current work. If preparation/replacement is small, move
to semantic execution rather than extending the old replacement diagnosis.

Sources: [`storage.rs`](../../crates/dreamvm-term/src/execution_word/region_set/storage.rs)
(`LiveB5Source`, `prepare_term_build_candidate`, `prepare_fragment_heap_copy`,
`prepare_multi_fragment_heap_copy`, `prepare_direct_fragment_tail`,
`try_install_prepared_term_tail`, `trace_b5_reachability`) and
[`ProcessHeap`](../../crates/dreamvm-gc/src/heap.rs)
(`prepare_fragment_root_install`, `install_prepared_mailbox_cohort`).

### P1: semantic safety is expressed at too many possible boundaries

The predecessor compares existing borrowed terms directly. Current compound
comparison establishes an instruction barrier, retained operand roles and
bounded semantic state. Each traversal projects words into qualified semantic
scalars/object loci and checks publication/owner identity as required by the
current reader interface. These are borrowed views; this does not imply rich
value allocation on every projection. Workspace buffers are reused.

A complete comparison can clear its holder/barrier and continue in the same
loan. `release_completed_lexical_semantic_read` releases its allowance while
reductions remain. Unfinished work, capacity service or publication changes
can instead end the slot, restore the owner, nominate semantic service and
later claim the resident again. Map lookup/update have separate retained
drivers; their successful outcomes can also continue in the same loan.

Bounded work, exact reduction accounting, suspension roots and malformed
payload rejection are required. The unresolved interface choice is preparing
the general suspension protocol before knowing whether a synchronous compound
operation needs it, and repeating source qualification within an already
qualified immutable lender.

**Question:** For the current compiler's comparisons and map operations, how
much work is actual hashing/equality/order traversal, how much is source/root
preparation, and how often does service really end the execution slot? Use
the same caller capture as construction research where it answers both.
Inspect actual paths before assigning a workspace's inclusive descendants to
workspace overhead.

**Likely design consequence:** retain one original qualified lender across a
complete useful operation/span; create resumable state at actual suspension
where the contract permits. Static source facts may be reused, while owner
movement, publication changes and required interrupt observations still demand
fresh checks. The existing grouped tuple/hybrid-child span demonstrates one
bounded way to share qualification; it establishes no whole-compiler gain.

**Stop condition:** if source preparation and service escapes are minor and
genuine semantic traversal dominates, investigate the traversal algorithm.
Do not remove validation because a parent symbol appears large.

Sources: [`ProcessImpl` semantic consumers](../../crates/dreamvm-interp/src/lib.rs)
(`shared_selected_semantic_pair`, `release_completed_lexical_semantic_read`,
running map consumers), [`storage.rs` semantic sources](../../crates/dreamvm-term/src/execution_word/region_set/storage.rs),
and [scheduler settlement](../../crates/dreamvm-sched/src/run_loop/mod.rs).

### P1: some semantic algorithms lose amortization as well

There are concrete differences beyond operation handoff:

- Structural equality/order of nonidentical Hybrid maps, including maps
  nested inside compound keys, prepares an `Ordered` schedule. It discovers
  base/overlay entries and sorts through binary insertion comparisons followed
  by `rotate_right` of the intervening schedule entries. That gives
  O(n log n) key comparisons but worst-case O(n squared) entry movement,
  before accounting for the cost of comparing compound keys.
- These schedules belong to the semantic operation and are dropped by
  `PreparedMapUpdateCandidateSemanticWorkspace::clear`. A subsequent
  comparison can reconstruct them. The predecessor's immutable HAMT storage
  shares a canonical key-order schedule through `OnceLock` when key order is
  stable. The earlier stable-merge construction correction does not change
  this separate semantic schedule.
- Current resident flat-map membership/GetMapElements compares successive
  keys from candidate zero. The predecessor first attempts validated binary
  search, then exact-equality fallback for misses or stale order. This changes
  ordinary successful lookup from logarithmic search to a bounded linear
  scan. The small-map limit makes this a limited multiplier, not a plausible
  explanation of the full gap by itself.
- Descendants acquire canonical resident roles and pair-visit bookkeeping.
  Parent/child descriptor projection can repeat along a traversed edge.
  Reused workspace and hashed pair visits already avoid some feared costs;
  there is no demonstrated allocation per node or linear pair-visit search.

Ordinary outer resident HAMT lookup correctly uses exact hash routes and
collision equality. The ordered-schedule issue concerns structural map
comparison and nested composite keys, not a universal linear HAMT lookup.
Identical resident objects also short-circuit. These bounds matter when
matching the mechanism to actual compiler work.

**Question:** Does the compiler repeatedly compare/order nonidentical Hybrid
maps or compound map keys large enough for repeated schedule preparation to
matter? Attribute that existing path and its logical map sizes in the bounded
compiler investigation. This is a sharper question than treating every map
operation as equivalent or tuning individual projection checks first.

**Likely design consequence:** amortize stable ordered schedules within the
original immutable map owner or change their ordering algorithm. Exact
dynamic identity ordering, owner/publication qualification and suspension
must remain valid. The predecessor explicitly declines its cache when order
is unstable; adding an unconditional cache would lose that contract.

**Stop condition:** if the relevant comparisons are rare or small, stop this
hypothesis. Do not rewrite HAMT point lookup or add a general cache on the
strength of an unmeasured worst case.

Sources: [`storage.rs`](../../crates/dreamvm-term/src/execution_word/region_set/storage.rs)
(`step_hybrid_schedule_order`, `PreparedMapUpdateCandidateSemanticWorkspace`,
ordered child-mode selection, `start_or_resume_routed_map_lookup`). Historical
`HamtMapStorage::canonical_order` and `flat_map_position` are available in the
benchmark-associated source under `dreamvm-term/src/term.rs` and
`dreamvm-interp/src/dispatch/maps.rs`.

### P2: the term JIT mostly generates control around interpreted operations

The current term body calls a local thunk per operation. The thunk indirectly
calls Rust, which contains panics, qualifies source/debit/poll/owner/IP, matches
the original instruction and invokes its canonical consumer. Grouped read
spans share some qualification. Other primitives still traverse individual
helper boundaries. The ABI deliberately gives generated code no term bank.

Each actual entry allocates a term continuation and opens its binding/lender.
`with_term_control_plan` calls `CompilerExecutionIr::bind` again. That scans
the module's functions and the retained IR's source-coordinate sequence,
despite the service already binding the immutable packet to the activated
module.
Its current runtime share is unmeasured, but its cost scales with function size
on entry/resume rather than useful instructions executed.

`CallOnly` always ends generated execution before the unpaid ordinary call.
Frames and backedges remain unsupported in this product. Original Pending
settlement is correct, but `finish_term_invocation` does not retain the term
continuation for that outcome. After Task completion it does not automatically
resume the generated suffix. Budget yield does retain the continuation.
Thus a function can pay admission/entry cost for a short guard prefix and
then perform the important call or materialization through ordinary execution.

Historical DREAM already used helpers for generic tagged-tuple/map tests.
However, its local leaf path ran in Dispatcher over the existing term bank,
used per-MFA compiled/negative HashMaps, and could retain qualified SCC calls
or enter already-compiled external targets. Actual historical Mix coverage is
not established, so it cannot explain the full current default gap by itself.

Pinned OTP likewise combines specialized generated paths with runtime helpers:
[BeamAsm](https://github.com/erlang/otp/blob/OTP-29.0.5/erts/emulator/beam/jit/x86/instr_common.cpp)
emits direct register/tag/capacity operations and uses generic comparison
helpers where needed. Its [equality implementation](https://github.com/erlang/otp/blob/OTP-29.0.5/erts/emulator/beam/utils.c)
traverses existing term structures. Helper presence alone does not determine
performance; the work performed between boundaries and at each helper matters.

**Question:** After cheap admission, does one hot compiler region remove enough
dispatch, qualification or repeated publication to repay native entry/helper
cost? Compare the actual supported paths of that region, including its calls
and Pending outcomes. A newly accepted opcode or passing invocation fixture
does not answer this question.

**Likely design consequence:** hoist immutable packet/module checks into the
existing exact binding, preserve a useful region across canonical consumers,
and choose a helper granularity that removes repeated work. A different private
product boundary may be necessary. Direct term access would require an explicit
qualified layout/lifetime contract; the current ABI does not supply it.

**Stop condition:** stop extending this product if one bounded region cannot
show a useful workload gain after admission correction. Redesign or remove the
experimental product. Do not build a coverage ladder around an unprofitable
operation interface.

Sources: [term emitter](../../crates/dreamvm-jit-cranelift/src/execution_word_lowering/term_control.rs),
[invocation helper](../../crates/dreamvm-jit-cranelift/src/execution_word_lowering/term_invocation.rs),
[canonical term lender](../../crates/dreamvm-interp/src/selected_native_term_control.rs),
[`CompilerExecutionIr::bind`](../../crates/dreamvm-ir/src/execution.rs),
and [native outcome consumer](../../crates/dreamvm-jit-cranelift/src/native_code_service/execution_word_invocation.rs).

### P2: receiver ownership changes the cost of a message

The preceding runtime shares compound backing through owning terms. Slice 5b
deliberately copies detached compounds into the receiver heap. For eligible
PID sends, current execution already remains in Dispatcher and borrows the
stopped receiver through the complete transaction. It still discovers the
source graph, translates it into generic values/nodes/field buffers/placements,
prepares a tail stage, preadmits terminal and arrival custody, commits and
restores or enqueues the receiver.

Removing Fragment backing therefore does not remove graph reconstruction.
Keeping a RunLease alive does not make the publication protocol small. The
gen_server alias reply is a separate ordered signal path with DOWN and alias
deactivation obligations; the ordinary PID-send improvement does not cover it.

**Question:** In one complete current hop, what are the costs of source
traversal, generic staging, actual graph copy, resident qualification and
arrival/terminal publication? Reuse the existing ring/gen_server workloads
and their historical interpreter controls. Their historical JIT-off results
change little, so JIT loss cannot explain the message regression.

**Likely design consequence:** if generic staging materially contributes,
simplify it while operating through the original qualified owners. If required
copying dominates, reopen the lifetime/copying policy. General attachment has
separate tracing, quiescence, retirement and density obligations under
[ADR 0049](../decisions/0049-coallocate-the-production-region-set.md).
It cannot be inferred from existing shared binary backing.

**Stop condition:** stop extending borrowed delivery lanes if protocol removal
has little current cost to remove. Reconsider the selected copying model when
its required work is the leading residual; do not restore the old owner as a
parallel runtime authority.

Sources: [ordinary Dispatcher send](../../crates/dreamvm-interp/src/lib.rs),
[complete local transaction](../../crates/dreamvm-sched/src/process_kernel.rs),
[graph-copy staging](../../crates/dreamvm-term/src/execution_word/region_set/storage/direct_copy.rs),
and [stopped resident disposition](../../crates/dreamvm-sched/src/resident_store.rs).

### P3: allocation and runtime context are multipliers

Opaque allocations still capture an origin, admit it to a locked address index,
charge counters and remove it on final release. Qualified allocator-aware
buffers bypass that index while retaining the original accounting handle.
The installation's [3.71 percent matched ring task-time increase](runs/allocation-origin-cpu-2026-10-09.md#complete-canonical-fragment-payload-custody)
passes its bounded activation gate. It does not establish the tax on compiler
allocation patterns or explain the much larger old/current gap.

Current samples also include identity access, trace retirement, microstate
phase changes and BIF context destruction. Some dynamic enablement and fresh
lifecycle checks are mandatory. Their repetition and temporary allocation
volume are implementation choices. The term-feature profile raises allocator
shares despite adding no new heap authority, making producer amplification a
more useful question than another isolated index variant.

**Question:** Which substantial current compiler operations produce temporary
indexed allocations or repeatedly establish unchanged context? Attribute the
producers through the same caller capture. Separate known-origin and opaque
allocation routes; do not claim that all temporary storage uses the index.

**Stop condition:** preserve exact origin/final-release and dynamic tracing
semantics. Remove redundant producer work first. Stop allocator/context tuning
if its actual cost cannot materially change the row.

### P3 and later: execution publication, startup and scaling

Fused integer recursion already executes natively. It still projects canonical
X/Y/parent state into private integer scratch on resume, checks the packet and
exit, and publishes canonical state at suspension/return. Required roots and
debit/interrupt behavior are distinct from this two-representation ABI choice.
For short leaves, canonical call/frame setup also limits amortization: current
nomination follows ordinary setup, whereas the preceding leaf entry could run
before ordinary frame construction.

Use existing zero-work controls to separate startup from body/publication on
the same subject. Do not subtract the Mix harness's different-subject boot
proxy. Fused tail execution's residual is not explained by missing recursive
coverage. Conversely, integer coverage cannot establish compiler performance.

All recovery rows here use one scheduler. Movement or placement cannot fix
their single-scheduler CPU cost. Birth placement already spreads unbound
children across online homes; the remembered all-births-on-one-home explanation
is obsolete. Useful scaling remains a separate measured obligation. The full
unchanged binary-parser row and wider basket still need current qualification;
a deadline miss supplies no performance estimate or differing answer proof.
Online-reduction correctness is a separate acceptance prerequisite: unbound
residents must evacuate and explicitly bound residents must park correctly.
Deferring scaling measurements does not defer those ownership obligations.

## Suggested next sequence

1. Resolve the observed cold-admission miss/compaction mechanism. Keep the
   experimental product off; do not add coverage while it taxes ordinary calls.
2. Collect one useful current ordinary compiler caller attribution. Use it for
   both construction/import and semantic operation decisions. The release
   DWARF attempt below supplies valid leaves but no useful parents; do not
   repeat an incapable capture or treat old parents as current attribution.
3. Select the highest-cost complete operation. Decide whether its cost comes
   from incidental preparation or a necessary property of the chosen layout,
   copying or suspension model. Change that boundary rather than its cheapest
   leaf. Preserve the original selected owner throughout.
4. Once admission is cheap, require one profitable native compiler region
   before extending the product. Decide whether helper/call/Pending granularity
   needs a different design.
5. Reuse narrow behavioral and pinned-OTP evidence during implementation. Run
   affected frozen workload rows when a meaningful boundary changes. Reserve
   integrated gate/nextest and final preflight for an acceptance candidate.

This sequence needs no new benchmark framework, permanent event registry,
source-spelling guard or exhaustive packet. It focuses on CPU and complete
operation costs. Memory accounting and density remain correctness/resource
constraints; small footprint differences do not determine these priorities.

## Explanations to retire or narrow

- The native flag alone cannot recover messages or compiler operations.
  Historical message JIT-off controls and the term-feature regression show why.
- Current completed compound comparisons do not universally force another
  quantum. Map drivers also have same-loan completion paths.
- Fitting imports do not universally traverse the retained graph. Single and
  eligible multi append differ from replacement and snapshot/output paths.
- Ordinary fitting term-tail construction does not universally rebuild the
  cold-record directory. Its lightweight source differs from generic imports.
- Missing append-first code, linear resident HAMT routing and dominant tuple
  updates are not current diagnoses. Live source and prior bounded evidence
  already reject them. Float/merge corrections must be treated as completed.
- Generic helpers existed in the old JIT and exist in OTP. Their existence is
  not a cost model; region size, helper work and transition frequency are.
- Old caller percentages cannot be accumulated or applied to the current tip.
  The latest self profile also cannot identify every caller or predict gains.
- Startup and scheduler placement cannot explain the large compiler rebuild
  gap. A fresh-VM no-op still executes substantial Elixir/Mix work.

## Evidence and replay

All raw recordings remain outside Git under
`/home/devuser/dream-main-disk/tmp/c1-post-closeout-perf/`.

- `before-reference-commit.txt` binds the historical DREAM/erly sources.
- `scoped-term-wrap-source.txt` binds the frozen same-source releases and their
  executable SHA-256 digests. Current research has no intervening source,
  harness, fixture or lock changes relative to that benchmark boundary.
- `scoped-term-wrap-*` and the command-prefixed logs preserve the qualified
  repeated timings and correctness boundaries.
- `structural-research-{default,term}-profile-macro.log` contains the complete
  diagnostic harness outcome. The matching `*.command` files distinguish
  rebuild, no-op and boot recordings.
- `structural-research-{default,term}-{rebuild,noop}-self.txt` retains the leaf
  reports. Default recordings contain approximately 4,000 rebuild samples and
  469 no-op samples; term recordings approximately 11,000 and 741.
- `structural-research-term-{observe,ready}-annotate.txt` retains the annotated
  admission functions. These are local event-period percentages.

The external diagnostic wrapper forwards the existing harness arguments to
the exact frozen executable with:

```console
perf record -F 99 -e cycles:u --call-graph dwarf,8192 \
  -o RECORD.data -- FROZEN_DREAM_EXECUTABLE HARNESS_ARGUMENTS
```

It is supplied as `DREAM_CLI_BIN` to `scripts/perf-macro.sh` with `ROUNDS=1`,
`SCHEDULERS=1`, CPU-2 affinity and the existing on-disk target/scratch paths.
The products run serially. Reports use `perf report --stdio --no-children`;
annotation uses the exact recorded executable and function. No Rust rebuild,
runtime instrumentation, benchmark-input change or full test sweep occurs.
DWARF does not recover useful inclusive parents from these releases. The
recordings are accepted only as leaf and instruction-block diagnostics, with
no new qualified wall-time claim. Follow-on decisions must retain these limits.
