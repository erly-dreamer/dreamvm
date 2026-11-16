# dreamvm-gc

Owned value detachment projects the canonical empty tuple to its portable
zero-word leaf after the same source and domain validation as other roots.
Single and cohort detachment preserve tuple semantics without publishing an
empty Fragment shell.

Ownership integration tests enable the term crate's `test-observability`
feature for Fragment lifecycle snapshots. Ordinary GC dependencies retain
resource accounting without recording lifecycle event evidence.

A destination holder-preflight refusal can consume the unique heap install
receipt to return the exact unchanged original heap to inert flight custody.
The same publication and lease must still qualify. An unrelated heap refuses
without consuming the receipt or either owner. No execution or collection may
occur between installation and this rollback; the original complete inventory
and source placeholder remain the scheduler's authority.

The lexical ProcessTermScope forwards owner-checked pin transfer and restoration
to the sole RegionSet owner. Refusal returns the unchanged original pin or
transfer carrier; success preserves the original publication receipt without
heap mutation or remapping. Complete resident and continuation transfer remains
the scheduler's responsibility and is not enabled by this pin operation.

Ordinary same-VM Fragment and bounded `OwnedTermCohort` mailbox installations
keep the complete stopped-root inventory through the existing nonmoving
tuple/cons append transaction, including immediate local PIDs and qualified
reference descriptors when the required words, slots and record bytes fit. Fits
retain the receiver backing and root coordinates. Ineligible graphs and
capacity misses consume the same admitted source through canonical replacement
in that install call. `ProcessTermScope` likewise exposes bounded nonmoving
Young-cursor builders for running BIF returns and stopped `DOWN` signal folds.
Root rewrite, FIFO admission, binary accounting and source
retirement retain their existing producer and terminal contracts.

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

Flat insertion preparation forwards the current root roles, activated
capability and work budget into one immutable comparison loan. A decided
tuple order needs no candidate root; an unsupported comparison returns the
ordinary FlatEntry admission with its attempted work charge. Promotion keeps
its mandatory key-root admission.

ADR 0049 selects the C1 heap authority. Every `ProcessHeap` owns one B5
`RegionSetOwner`; stopped collection consumes complete `ExecutionWord` root
inventories. The arena and snapshot collectors are deleted. Attachment remains
a separate schema opening.

Shallow record append attempts retain exact publication identity, qualified
local inputs and the prepared literal cohort. Fitting results preserve physical
binary accounting and all resident roots. A moving fallback validates the same
publication and original source words before rebinding complete-root ordinals.
Unpublished sources retire through their existing containment on refusal.

A sealed rootless scalar result resolves through the canonical plan and atom
resolver after exact process lease qualification. Small integers, atoms and nil
revalidate ordinary destination publication admission after resolution, so a
callback that closes the domain returns the original unpublished plan. They
need no destination scratch, heap mutation or allocation debit. Every other
plan retains the ordinary selected tail installation and complete-root fallback.

Yielding owned return builds use recoverable source preparation and return the
original role cohort and semantic plan after installation. The scheduler moves
that recipe into its existing cleanup receipt on success and refusal, retiring
each owner after the running lease ends. Unused supplied roles preserve their
ordinals without copying unreachable graphs into the destination.

The process heap owns the cumulative committed-construction quantity sampled
by selected call-memory profiling. Sealed result plans carry semantic
allocation words separately from physical direct storage and reservation
sizes. Tuple, cons, canonical identity and boxed-integer costs advance the
counter once after successful publication, including a commit whose
subsequent detach fails.
Preparation, reservation, reuse and collection relocation do not advance it.
Fresh imported tuple, cons, identity and binary words advance the same counter
through the existing import report. OTP's `erl_bits.h` defines the binary
quantity: an inline HeapBits uses two header words plus its rounded machine-word
payload; a leased window uses five SubBits words, with three BinRef words for
the first admitted carrier. Aliases preserve the existing copy plan's carrier
deduplication. Reused coordinates and canonical literal origins do not advance
the counter. Direct binary construction and other cold-object semantic
accounting remain explicitly uncovered; physical backing or descriptor bytes
cannot substitute for OTP's allocation quantity.

Canonical boxed-integer construction uses one BEAM header word plus the
normalized Eterm-sized magnitude digits from OTP's `big.h`. Values normalized
to canonical Small integers allocate no box. This construction census does
not establish young-heap occupancy, generation maturity or a continuation's
capacity admission; those boundaries retain their original heap owners.

## Purpose

`dreamvm-gc` owns the per-process heap, generational collection policy, mutable
root contract, and GC accounting. Collection is
synchronous for one process; it does not stop sibling processes or scheduler
threads. The crate performs no I/O and has no async runtime dependency.

Selected yielding builders reuse the complete-root term-build transaction for
bounded chunks containing tuples and flat maps. Its physical build
is not billed to the scheduler. Rooted list chunks and rootless PID results
use the same recoverable fitting-tail transaction as other sealed results.
The fitting term-tail transaction refuses an active encode fence before atom
resolution or complete-root admission, retaining the original recipe or pending
receipt for retry after the raw encoder retires. It borrows exact pinned-root
scratch with its original allocator. On a capacity miss or refusal, the pending build keeps
that same scratch until its separate complete-root fallback prepares the
moving cohort. Root ordinals, publication checks and refusal custody remain
unchanged.
A capacity miss retains the opaque prepared plan and exact owner-publication
stamp. Its fallback validates that stamp, admits every moving root and uses
the ordinary builder and binary accounting transaction.

Fitting activated tuple/cons batches use the term owner's checked nonmoving
tail writer before root enumeration. Ready results use the existing opaque
thread-bound cohort and preserve resident roots and binary accounting. Shape
and capacity misses retain the exact prepared batch for the ordinary
complete-root installer. Refusal returns its source ownership for contained
retirement; no empty inventory is manufactured for this path.
One-role completed cohorts use inline output storage through their consuming
iterator. Nil and empty tuples retain their one-role cohort even with zero
heap stock. Wider outputs keep their preadmitted storage. Literal-area claims,
attached Fragment handoff and thread-bound publication keep the same owners.

Selected literal imports preserve aliases through actual Area bindings and
same-VM Fragment transfer. Detached provenance remains qualified by its exact
activation, VM, and Fragment object coordinate; it does not retain callable
code or an original backing pin. The resident heap keeps no weak origin cache.
Fitting direct imports remain nonmoving; a capacity miss retains the prepared
source for installation under the complete moving inventory.

An import commit carries move-only admissions for each exact literal area it
borrowed. Fused owned-term and module-literal builders reserve shared output
custody before the RegionSet swap, so split cohort values can outlive their
iterator without losing the claim. Direct module-literal batch outputs use the
same preallocated cohort custody. Tuple unpack returns its move-only custody
to the caller, which keeps it through the actual root or holder publication.
The claims are transient output custody, not process-heap or process-header
state.

## Ownership and roots

Each process owns one `ProcessHeap`. Only its scheduler owner may mutate or
collect it. The actual worker can lend `ProcessGcScratch` through the
same admitted collection. It retains at most 32 KiB of cleared inert input
root words beside Term's bounded Young staging. Borrowed mutable root slots
stay in their original complete inventory and never enter the cache. The
scheduler seal and Rootset share one slot buffer with inline seats for up to
64 roots. Wider sealed cohorts retain their original admitting allocator;
larger standalone Rootsets keep their global-allocator backing. All seats must be present before
forming a Rootset, independently of the backing choice. Normal
refusals return cleared word backing; an unwinding operation drops its private
backing. Standalone callers use an empty default workspace. These buffers do
not change process heap limits, reductions or root roles. Selected collection receives the scheduler's complete mutable
`ExecutionWord` inventory. The inventory includes registers, stack slots,
dictionary bucket roots, mailbox and signal payloads, exceptions, continuations,
and pending runtime terms. `ExecutionWord` is a storage word; the heap and its
lexical scope remain the sole projection and mutation authority.

Root admission binds one owned scan identity to an unchanged owner loan. Its
first word validates that identity before examining the word tag. Later words
reuse the proof under the immutable loan and retain their exact direct or
external locus checks, sharing one lazy checked layout. A rejected identity
stays unvalidated; an empty inventory keeps lazy admission. The view ends
before fulfillment, build, relocation or collection mutates the owner. It does not cache an
inventory or grant authority to skip any category or root.
The scope also forwards the term owner's one-shot lexical class, Small-order
and exact-equality projections. They return typed scalar results only, retain
the same immediate canonical checks and compound root admission, and hold no
term view beyond the current scope call.

The scheduler examines the full allocated X and Y storage. It omits immediate
words from the mutable `Rootset` because they cannot contain process heap
pointers or require rewriting. Reducing examined storage needs an exact
liveness source; guessing from a resume instruction has omitted roots before.

Qualified immediate-only module literal batches return an opaque process
cohort without constructing an inventory. The source VM receipt and exact
destination lease are checked before conversion; owner storage, scope epoch,
binary accounting, and all existing roots remain unchanged. Compound batches
return intact for the complete-inventory installer. Refused immediate batches
remain available to the caller beside the typed failure.

Full physical Y-stack scanning does not make a source-proven dead frame live.
The lowerer records the paired instructions produced by `call_last` and
`call_ext_last`; as the logical deallocation executes, before any scheduler
boundary can observe the split pair, the interpreter replaces exactly the
retired physical slots with nil. Ordinary `Deallocate` has no such proof and
preserves latent slots for outer-catch restoration.

Root completeness and exclusive process access are safety invariants, not a
sandbox. DREAM trusts validated bytecode and complete runtime bookkeeping.
Hostile workloads require a separate process or OS boundary.

A fresh heap records whether it has completed collection. Copied spawn
arguments are not mature data; its first overflowing reservation takes the
full-sweep resize path, preserving OTP's zero minor-GC count. The scalar is
updated only after collection commits. Root inventory slots do not add to
physical heap occupancy.

Collection selects its next young and old limits from the original marked
facts before allocating replacement storage. The same pure sizing transition
serves ordinary and deferred collection. Original max-heap admission precedes
geometry selection. Deferred admission retains its original request and
before-collection policy observation, then selects geometry only when resume
is allowed. Selected limits publish only after the replacement and complete
roots commit. The term owner reserves physical young
space for the selected semantic free headroom above the actual young
destination, including retained literal words. Mailbox-exclusive reachability
and semantic cold-object charges do not become additional direct-word seats.
Nonempty ordinary collections preserve existing physical capacity; an
all-dead ordinary replacement retains only its selected floor. Hibernate
keeps its intentional exact-live shrink. This geometry does not request
another collection or change semantic limits, max-heap verdicts or GC charges.

The term owner now preserves its existing Old direct allocation and cold slot
directory during Minor. A zero-capacity Old direct buffer may still accompany
Old cold owners; if promotion needs direct reserve, preparation allocates it
before the same core commits. The physical reserve tracks `old_len + young_len`
when an Old buffer has capacity, independently of the semantic size policy.
Ordinary Minor traces Young roots and promotions while retaining Old storage
and garbage until Full or Hibernate. Exact arbitrary Old exclusion queries
may still require Old reachability attribution.

## Process heap contract

[ADR 0041](../decisions/0041-separate-execution-words-from-term-ownership.md)
assigns this crate the collection-policy and exclusive-mutation side of the
selected RegionSet and root-inventory boundary. `dreamvm-term` owns the
backend-neutral storage and projection core, so lower-layer native borrowing
does not depend upward on this crate.

`ProcessHeap` contains one `RegionSetOwner` and no young or old `Term`
vectors. A lexical `ProcessTermScope` borrows the exact current
`ProcessHeap`; it can project, build, transfer, account, and collect without
returning a raw word, storage owner, or second heap capability.

Its callback-scoped term-read loan forwards the term owner's lazy immutable
source reuse across several exact lexical reads. The loan closes when the
callback returns, before heap mutation, collection, or resident handoff.

The selected `Rootset` stores mutable `ExecutionWord` slots. The scheduler's
typed `RootInventory` is the sole classification authority and supplies the
complete category-major inventory to the stopped heap transaction. An
`ExecutionWord` is inert storage, not graph ownership or projection authority.
The scoped dictionary reader walks only the selected hash bucket for point
operations and all buckets for list results and introspection. Its private
tuple replacement and collision unlink forward through the original heap's
exclusive RegionSet loan; a moving build retains exact source pins and
publishes the changed bucket heads with the result in one cohort.
Owner-replacing installs retain the inventory's semantic refresh beside those
slots. Their common rewrite terminal first publishes every rewritten root and
then refreshes retained map, query, lexical, and yielding workspaces under the
same scheduler lease. A failed install consumes neither step. Collection uses
its separate refresh receipt, so each committed rewrite refreshes once.
Original send and receive TRACE primitive holders retain separate optional
semantic-pair authorities beside the interpreter's yielding pair. Each binds
its own sealed category geometry and uses the same post-rewrite refresh;
these original owners may coexist without overwriting one another's receipt.
The absent-message case allocates no reconciliation cohort.
Upper scheduler publication and native-only integration remain part of the
workspace cutover.

Off-VM recoverable construction retires foreign owned sources and invalid
semantic plans at a permanent failure terminal. Allocation and capacity
refusals retain the unchanged source and plan for retry.

Scheduler-owned construction reuses a private zero-root scratch heap for
selected off-VM calls, sends and eval arguments, and source-free native send
and exit recipes. Its immutable output owns its backing independently before
reset. Reset retires typed cold records under containment, clears only the
previous live direct prefixes, invalidates publication stamps, and restores
fresh policy counters. Canonical vacant-tail checks remain active. The cache
retains at most 128 KiB of total published backing, including cold directory
capacity; larger builds drop their scratch owner. It retains no values between
calls, and an unwinding build withdraws its heap from the cache.

The lower transaction boundary is current for these typed inputs:

- sealed Fragment root batches and detached mailbox cohorts;
- `OwnedTerm`, one-backing `OwnedTermCohort`, and independently backed owned
  import batches; and
- direct `PreparedTermBuildPlan` construction into unpublished resident
  output slots.

The same boundary now supports three enclosing transactions. A lexical
`RegionSetPinnedTerm` can join a direct build without becoming a published
root. Activated module literals and ordered `OwnedTerm` inputs can each be
imported as private builder roles while an enclosing result is built and
published through the same owner replacement. The module-literal route admits
the ordered Attr and CInf roles; the owned route preserves backing cohorts and
aliases.

Provided exception traces use this pin-aware boundary after full lexical
validation. A short modern trace keeps its exact source root. A trace needing
OTP truncation or legacy-frame normalization captures only the selected prefix
as opaque pins, then builds the normalized list under the complete process
inventory. Failure before owner publication leaves the supplied trace intact.

`ProcessTermScope` also owns the lower publication helpers needed by resident
holders. It mints and recognizes the interpreter-only non-value sentinel,
detaches one value or one shared-backing cohort, and unpacks an opaque built
tuple into a fixed unpublished output array only after validating its complete
shape. These helpers expose no execution word beyond caller-owned slots.
Map point deletion uses the same stopped complete-root transaction as point
update. The scope copies the exact root words, asks the RegionSet owner for a
source-free removal receipt, and publishes rewritten roots and binary virtual
heap totals only after the owner commits. A missing key commits a no-op and
retains the original map root.
Resident map snapshot key and value results use an admitted complete inventory
to cons one existing item onto the accumulating list. Vacant B5 young capacity
publishes without moving roots; exhausted capacity grows the sole owner and
rewrites every admitted slot before returning an opaque built result. The
scope preserves binary-vheap usage because this step adds no binary lease.
Sealed cons recipes use the shared YoungCursor writer without a storage-side
batch limit. Their selected source pins validate under the current owner
before vacant capacity appends without a complete-inventory scan. Exhaustion
returns the same stamped tail-build receipt as other construction families,
consumed under the complete root inventory for geometric growth. The transaction rewrites its complete prefix and transient pins once,
refreshes semantic workspaces, and returns the retirement incident for scheduler
reporting. The scheduler bills nothing for the move; the
BIF that returns the term bills its own work. Vacant destination initialization and late
allocation refusal remain covered even when the transaction never commits.
Inventory construction has its separate existing charge. Every refusal before
publication preserves the source slab and heap owner.
The resident map-query collection category carries its ordinary roots,
semantic roots, and separate result slot. Postcollection refresh receives the
first two ranges while the result slot remains in the rewritten root inventory.
Selected-send cohorts retain their original fee-role mapping while the existing
projection removes inline roots from lower detach. Inline roles contribute zero;
compound roles select TERM's completed occurrence subtotals. The observation
moves out beside the finished owned cohort, so trace preparation and publication
retry can retain it without retaining a heap loan or an Area admission.
A completed observation can consume itself into exact paid word counts only
when it retains neither literal Area owners nor claim storage. Stale or
incomplete pricing and retained literal custody return the unchanged observation
for the ordinary final-admission transaction. This narrow extraction needs no
heap mutation or source rewalk.

Immutable selected-send payload and label preparation uses the same detach
engine with no resident coordinates. Its paid prefix preserves inline roles,
canonical reference sizes and original ordering. Owning replacement retains
only eligible literal origins. Original inputs and replaced observations stay
in typed custody until postlease cancellation. An allocation-failed traversal
is not resumable: recovery returns the original paid roles and an invalidated
observation, and the next turn starts a fresh bounded preparation.

The cohort form uses one move-only detach session from shallow root validation
through source discovery, literal planning, output word and field writes,
structural validation, backing and manifest preparation, and final cohort
admission. The session keeps one alias memo across roots and carries the copy
purpose and source-origin relation. Its work receipt accompanies `Pending`,
`Ready`, refresh, and refusal results, including work performed before an
error. Wide fields, raw payload words, manifest entries, and validation visits
advance individually; allocator latency itself is not a cooperative work
unit.

After collection, the session requalifies source nodes parent before child
from the original roots and typed selectors. It preserves already prepared
output while refreshing source-relative carriers, then pins the whole admitted
carrier set only at the final publication boundary. Cancellation retains
partial output and lower owners until an outer owner can retire them after the
heap and resident loans end. Synchronous adapters drain this same session.
Scheduler paths that retain a continuation advance it cooperatively; other
runtime callers remain synchronous and must not be described as yielding just
because the shared implementation has a cursor. Physical detach work remains
separate from BEAM reduction debits.
A callback-complete selected counters result uses the rootless recovering
builder. Complete-inventory refusal returns the unchanged portable plan for
same-IP settlement retry. Exact-domain, plan, root-scratch, and later build
failures remain terminal. The builder admits no transaction-local pin, so the
retained plan adds no mutable process roots and can survive collection without
reinvoking native code.

Writable binary settlement is another purpose-bounded use of that sole scope.
The GC facade admits the complete running inventory before preparing an active
append or fresh construction writer. Empty accumulator initialization can use
its existing rootless tail attempt first; a capacity miss retains the same
prepared writer and epoch for complete moving-root admission. Preparation
returns the exact source and reserved tail on every precommit rejection. A fitting current-writer append preserves the
owner and root coordinates, preparing its new window and backing growth before
mutation. The moving fallback rewrites every root. Installation publishes the
unpublished writer into the holder and reports any retirement incident after
an owner swap; such an incident is terminal and can never retry phase one.
Tail finish accepts only that current descriptor epoch and is allocation-free.
It writes the previously unreachable suffix before descriptor and destination
publication, so a later put failure cannot expose partial tail bytes.

The same facade builds an empty active accumulator for `bs_init_writable`.
Inventory or schema rejection is an invariant failure, root-scratch and host
allocation rejection are retryable, and the result remains unpublished until
the caller commits X0. Neither facade exposes a mutable byte slice, descriptor
coordinate, or cloneable writer lease.

Selected introspection uses the same sole scope for retained-key comparison
and result transfer. `with_pinned_term_ref_pair` validates one opaque build pin
and one sibling word against the exact current owner, then lends both only to a
higher-ranked callback. `detach_term` classifies and transfers one resident
value without exposing its word or Fragment coordinate.
`ProcessRegionTermBuilder::build_detached` fuses destination construction and
that exact-one detachment, so no intermediate `ProcessBuiltTerm` is published.
The inverse trap-resume terminal,
`ProcessRegionFragmentInstaller::install_prepared_detached_term_built`, imports
one detached value and returns only an opaque unpublished built result. All
three terminals retain the admitted complete root inventory and report typed
precommit or post-owner-swap failure rather than reopening heap authority.

The qualified recovering off-VM owned-plan builder preserves the exact
preparation rejection beside unchanged source roles and plan. Its caller can
finish a permanent atom-cap refusal without replaying source encoding; storage
refusal remains retryable. The existing unqualified builder preserves its
source-conserving retry contract for other destinations.
A compound owned role from another VM is a permanent installation refusal,
so the consuming off-VM terminal retires each original role and plan under
panic containment. It never retries unchanged foreign provenance.

An off-VM channel alias has no process heap or resident root inventory. Its
purpose-bound `ProcessHeap::build_off_vm_owned_plan` terminal therefore creates
one temporary RegionSet, admits an exact empty root map, builds and detaches a
zero-root semantic plan, and publishes only canonical `OwnedTerm` ownership.
The temporary owner never escapes. The caller retains its higher-level recipe
until success, so owner creation, plan qualification, capacity, and build
rejection remain retryable. Detach or immutable publication follows the sole
temporary-owner swap and is terminal rather than replayable.

Process-owned exit fanout detaches its ordered source roles once after exact
reservation of every destination. Earlier destinations clone immutable role
owners; the final destination consumes its selected original prefix. Unused
source suffix roles retire at operation end. Prefix arities, destination order,
shared Fragment manifests and source validity on refusal remain unchanged.

After a Rust-host terminal has deferred, its process heap is no longer the
authority for a later terminal-producer panic. The purpose-bound
`fanout_replacement_owner_exit_reason` boundary consumes that one sealed
`OwnedTerm`, requires a nonempty destination census of one-role cohorts, and
pre-reserves every destination plus the outer fanout before cloning any owner.
Allocation or schema rejection returns the intact reason. Success preserves
the caller's exact destination order and performs no allocation after the
source is consumed. Existing trace-label roles remain in the prepared
owner-exit transaction and never enter this replacement fanout.

Ordinary owned inbox imports first attempt exact nonmoving tail installation
under the original process owner lease. This branch needs no execution-root
inventory because it preserves every prior coordinate and performs no
collection. A miss returns the original batch to the existing lazy root
admission and moving installer. Source and destination qualification
remain fresh within the same call; no root proof is retained or cached.

When a private process recipe pairs a replacement reason with a retained trace
label from another backing, `prepare_guarded_owned_term_import_batch_install`
admits the complete holder root inventory and reserves exact root scratch
before consuming the independently backed owners. Inventory and scratch
rejection therefore leave the pair available for stable-front retry. After
those retryable gates, the existing import-batch planner and installer move
both roles through one atomic destination-owned RegionSet transaction. This
boundary does not join the sources into a cohort or expose either value.

Message detachment retains the source-resident positive-integer
classification needed by I/O geometry replies beside the selected detached
body. The classification is complete before immutable ownership leaves the
source and does not reopen the detached owner for projection.

System-task dispatch uses the narrower tuple-child variant of the same law.
After the native BIF outcome is validated, the running inventory admits the
exact request tuple and `detach_owned_tuple_element` moves only its request-ID
child into immutable ownership. Reply installation pairs that owner with a
fixed semantic tuple-build plan under the requester's complete inventory; a
temporary inventory, scratch, or allocation rejection retains the source for
FIFO retry.

Each preparation validates the exact scheduler term domain, resolves atoms,
checks output arity, obtains the complete destination root inventory, and
reserves root scratch before consuming a source or publishing a result. Typed
preparation failures return the intact source. The move-only installer then
performs the RegionSet transaction, settles binary virtual-heap accounting and
prepared output slots, and has no fallible publication step after commit.
Ordinary term-build growth includes checked cold-directory growth and its
typed-record reserve before inventory admission. A later fitting fun result uses
the existing nonmoving tail writer under the same complete-root contract.

Ordinary selected stateless results qualify transaction-local pins before trying
the existing nonmoving tuple and term-tail writers. Fitting results publish
without enumerating complete process roots. A miss retains the prepared plan,
local input cohort and exact owner publication; fallback rechecks that receipt,
admits complete roots, and prepends their ordinals before the existing moving
installer. No temporary empty inventory substitutes for complete moving roots.

The scalar snapshot terminal appends bounded immediate Direct/Area key or
value prefixes. Qualified map and accumulator
pins first try the nonmoving owner writer. A capacity miss retains the original
source-free batch for complete inventory admission and checked growth. The
owner validates every selected head and destination cell before writing. The
scope applies any complete-root rewrite and settles binary virtual-heap
accounting before the interpreter publishes the accumulator and matching cursor.
A compound-first miss advances neither owner nor snapshot.

Direct and cold descriptor references remain qualified by their owning
RegionSet and generation state. Full retirement and reuse require a trace of
every selected root, reachable interior, descriptor child, and retained lease.
The current lower coordinators prove those transactions for their admitted
inputs. The collector is selected in every crate composition, while the final
all-holder graph still requires upper-layer integration. Module-literal
activation and import are implemented for the selected lower boundary.
Attachment remains a separate 5c selection.

Slice 5b is complete only when every selected runtime holder and producer uses
this boundary, the complete root inventory drives minor, major, full,
hibernate, and teardown collection, and the legacy `Term` and `OffHeapTerm`
heap paths are deleted. A later allocation-policy change may replace physical
mechanics without changing the word, root, Fragment, manifest, or public Rust
boundary.

The [term migration design](../design/term/term-heap-kernel-migration.md) owns
the complete contract and evidence. The
[holder and detachment inventory](../design/term/execution-word-holder-inventory.md)
owns conversion and deletion prerequisites. No production word constructor
lands while those documents or the `dreamvm-term` scope disagree.

Measured nonmoving builds check their direct-word lower bound before reserving
cold records or invoking their writer. The segment uses the same Young extent
and retained Old-reserve constraint as the actual cursor. A refusal leaves cold
storage untouched and retains the caller's ordinary rooted growth fallback;
additional identity or HAMT words still use cursor rollback.

## Scope segment

`ProcessHeap` holds its `RegionSet` owner and a `ProcessHeapPolicy`.
`ProcessTermScope` pairs a `RegionSetSegment` (see the `dreamvm-term` storage
segment section) with the policy, so every read in a scope shares one
qualification. Growth, collection, moving installation and cold-slot
installation go through the segment's mutation guard. `try_put_list` and
`try_put_tuple` append a fitting cell and account its words; a capacity miss
returns `None` for the caller's existing build path. Scope methods for the send,
ingress and install paths still call term functions that qualify the owner
themselves.

`ProcessTermScope::reborrow` creates a nested scope over the same owner,
qualification state and policy. The nested value cannot outlive its mutable
borrow of the parent scope. `dreamvm-process` uses this hidden boundary to
hold the reborrow in its unwind-safe typed lender; it does not open a second
owner or reset qualification.

## Collector configurations

The sole collector uses the process's B5 RegionSet. Its root transaction
prepares the complete inventory before replacing the owner, then rewrites the
admitted slots and publishes collection statistics. The retired Cheney arena
collector, its thread-local guard, diagnostics, benchmark, and feature are
deleted. Git retains their historical evidence.

Current verification exercises the selected heap, root transaction, collection,
and integration tests directly. Retired shadow collector and density trials
are source history, not a second runtime authority or current measurement.
The [Term scope](dreamvm-term.md) owns the selected safe physical storage.

## Collection and sizing

The pinned Linux x86 runtime reports `jit:ns` without frame pointers. OTP's
`erl_vm.h` selects one CP word and a three-CP redzone for that native-stack
build, so bytecode checks and GC use `S_RESERVED = 4`. Runtime message fitting
instead uses `HEAP_LIMIT`, subtracting `S_REDZONE = 3` before its strict fit
comparison. The original bytecode/GC producers use the former quantity,
while original message-fit producers use the latter. The standalone Rust-host
GC soft threshold remains one word under its own named contract. None is a
Rust physical stack-safety rule: interpreter stack and RegionSet backing have
separate owners. Other OTP builds can select different CP/redzone sizes; the
boundary oracle explicitly requires the pinned no-frame-pointer native JIT.

The external-MFA reservation fixture establishes an empty traced Full baseline
and retains every adjacent Sequence boundary row. Its compiled target trims
to one Y slot before the call; the pinned `seq_loop/3` has no frame and checks
each original four-, two- or one-cell group. The explicit baseline Full reports
stack size five in OTP and three in DREAM, a separate existing wrapper-frame
observation. The baseline and adjacent allocation boundaries do not establish
complete collection geometry. The purpose-specific reserve and message-fit controls
qualify their original admission consumers independently.

Remote introspection constructs its reply in a private same-domain heap after
qualifying the original source pins. One ordered source detach preserves
aliases among dictionary, code and other pinned reply roles; the original
owned-role builder installs the enclosing result only in that private owner.
The target retains its request and source roots until detached construction
succeeds, then the existing completion publishes once after restoring its
lease. Contained retirement remains part of that original completion.

The before-query message-fit control and the send-first control agree with
pinned OTP on the same mixed contiguous/fragment rows. An idle target with a
180-word rooted list and a 233-word maximum survives its GC-info query; building
the reply does not add response words to its heap or trigger target collection.
Query-input source admission remains separate from response construction.
Snapshots use the original logical stack count, including saved continuations.
GC-info and trace heap_size exclude original direct Fragment placement and
mbuf_size reports those words instead. Collection incorporates eligible on-heap
message allocations into Heap before publishing the mature prefix; retained
attached Fragment allocations remain Fresh. Complete message roots survive
both transitions. Immutable literal Area allocations are excluded from semantic
`heap_word_observation()` and post-collection survivor sizing; process-owned
copies are accounted at their actual allocation and age.

Off-heap mailbox exclusion subtracts semantic occupancy from the same source
census used by collection admission and settlement. Binary windows use OTP's
HeapBits/SubBits size, including an owned BinRef shell once, independently of
B5's physical direct extent. The checked subset relation holds for fresh,
fragment, survivor and old objects, before and after relocation. OTP's
`erl_gc.c` minor and major maximum-heap checks consume heap usage rather than
storage-format metadata; binary payload credit remains a separate quantity.

A message's fragment words join `total_heap_size` only once its receiver takes
the message, in either queue mode (`erts_save_message_in_proc`). The copy that
delivers a message reports its fragment words when it lands outside the heap
(including bare references, floats, and cold-only terms placed in message
fragments via `placed_in_fragment`); the Inbox keeps them beside the queued
entry, adds them to a received counter when the entry is removed, and clears
the counter and every queued entry at a completed collection. `mbuf_size`
reflects both received fragments and queued on-heap fragments via
`Inbox::mbuf_words()`. `total_heap_size` is the visible young block, the old
block and `mbuf_words`. A process whose received counter exceeds its free block
(young limit less contiguous heap and stack) is due a collection at its next
scheduler boundary. `process_info` reports the BEAM-visible young and old
blocks, which a minor collection sizes from the semantic young usage, attached
fragments included, as OTP's `minor_collection` does at
`next_heap_size(stack + max(usage + mbuf, need))`.

Native host collection includes unread messages under the same complete root
admission as ordinary resident work. Its scheduling hints can request Minor;
the canonical sizing rule still selects Full when Old capacity and the mature
prefix are both empty. Off-heap exclusion subtracts only exclusive mailbox
reachability. Retained marks freeze both the source observation and that exact
excluded root range until resumption or terminal cancellation.

A minor collection promotes live survivors from the previous collection to
old space. Newer live allocations remain young and become survivors for the
next collection. Stopped growth preserves that boundary; full and hibernate
collection reset retained objects to young survivors. This follows OTP's
original high-water boundary for direct words and resident binary-lease slots.
Minor binary-vheap settlement retains the prior old credit and adds only the
actual charged young survivors promoted by the same mark. It does not replace
that credit with the physical OLD lease census: literal relocation can create
owned OLD leases without immediate policy credit. Full still recomputes usage
from the complete reachable census. The retired tuple/binary owning control
preserves zero credit after copy and Minor, then credits the retained payload
after Full. The existing rootless target service owns the ordinary Major and
subsequent literal relocation under one accepted request.
Eligible persistent bindings retain a complete source-qualified key/value
literal area, including supported FlatMap and HAMT graphs. Point lookup keeps
the same value source, and process imports may admit its area while the binding
remains published. A Fun or NativeRecord anywhere in either root makes the
whole binding copy-only. The
[persistent-term scope](dreamvm-persistent-term.md) owns binding eligibility
and lifetime.
Minor collection retains old direct and cold objects through their original
children until a full collection can reclaim them. When Young capacity is
unchanged and the final physical live prefix leaves vacant space, the term
owner commits a fully prepared image into its existing Young buffer and
refreshes the complete roots and Fragment receipts. A full prefix or larger
selected capacity uses the existing replacement path. It escalates to a
major collection when old space is full or `max_minor_gcs` has been reached.
`minor_escalates_to_major` is that condition as a standalone predicate, and
`ProcessHeapObservation::minor_escalates` publishes its answer. The scheduler
reads that field both to choose the collection kind it runs and to name the
kind before the sweep starts (`gc_minor_start` versus `gc_major_start` for the
trace stream), so the two cannot disagree. A major collection places all survivors
in fresh young space, frees old space, and resets the minor counter. Hibernate
uses the major path, runs resource cleanup, and then shrinks young space to
`max(INITIAL_HEAP_SIZE, live + 1)`.
For the selected RegionSet, `live` is semantic BEAM-word occupancy excluding imported
module literals rather than the number of cons cells.

The size policy follows the pinned 64-bit OTP reference:

- `INITIAL_HEAP_SIZE` is 233 words;
- `heap_sizes_slice()` returns OTP's 137-entry growth table;
- `DEFAULT_MAX_MINOR_GCS` is `u16::MAX`;
- `BIN_VH_MIN_SIZE` is 46,422 words;
- `next_bin_vheap_size_with_floor` applies the OTP floor and table rounding;
- a new or fully swept heap has no old-generation allocation.

A second budget covers off-heap binary payload. A refcounted binary occupies a
fixed handful of heap words no matter how many bytes it retains, so the heap
limit alone cannot notice a process holding megabytes of binary. Each generation
therefore also accumulates the retained payload in BEAM words, matching OTP's
`orig_size / sizeof(Eterm)` rule and OTP's on-heap threshold. `bin_vheap` covers
the young generation and `bin_old_vheap` the promoted one. Passing the young
limit makes a collection desired at the next slot boundary; reaching the
promoted limit escalates the next minor to a major, because only a full sweep
releases promoted payload. Both limits are floored at `min_bin_vheap_size`,
but the floor and live limits have distinct update authority. Spawn and spawn
options initialize the rounded floor and both limits together. A runtime
`process_flag/2` changes only the floor; the current limits remain observable
until their owning collection transition. `system_flag/2` replaces the
VM-local floor with the heap-table ceiling of its request, so it may lower the
boot default as well as raise it. Young pressure is strict `usage > limit`,
while old pressure escalates at equality. A minor resets young usage, adds
survivors to old usage, resizes only the young limit, and leaves the old limit
unchanged. A full sweep resets old usage, resizes the old limit from pre-sweep
young overhead, and resizes young from its survivors. These transitions follow
OTP 29.0.5 `bif.c::process_flag_2`, `bif.c::system_flag_2`,
`erl_process.c` process initialization, and `erl_gc.c::sweep_off_heap` plus
`do_next_vheap_size`.

`ProcessHeap` owns those five binary virtual-heap words as one private Copy
policy value. Spawn, import, map update, direct build, mailbox publication,
minor collection, full collection, hibernate, young credit, and
`process_flag/2` replace that complete value at their commit point. A rejected
RegionSet transaction leaves all five words byte-for-byte unchanged. The term
kernel reports only physical young and old usage; it never owns or
reconstructs the process limits or floor. `ProcessFlags` therefore carries no
second `min_bin_vheap_size` field, and process-info reads the floor from the
same heap observation used for the four live binary-vheap values.

The selected B5-backed `ProcessHeap` tracks qualified destination leases
through typed Fragment, owned-value, mailbox-cohort, and direct-build
coordinators. Completing every runtime producer, holder, and collection
terminal remains part of the integrated cutover.
`process_info(Pid, garbage_collection_info)` reports both generations and
both live limits.

Limits are logical collection thresholds rather than Rust allocation
capacities. Qualified semantic occupancy includes direct objects and normalized
boxed integers, finite floats and ordinary identity shells. Their canonical
header, payload or identity quantity contributes once per original object.
Internal PID and Port values contribute zero. A committed O(1) stock serves
ordinary process-heap observations, GC-info, collection sizing, the old-full
Minor gate, contiguous slot pressure and on-heap admission. Fitting appends
update the stock from exact producer extents. Collection publication reuses
its exact marked totals; literal release and root-sensitive literal grafts
use the current census. The stock counts direct objects, normalized BigInts,
Float at two words, ordinary Ref/PID/Port identities, Fun, FlatMap and owned
BinaryLease shells, MagicRef, Resource, MatchContext and NativeRecord.
Literal-reachable direct and cold descendants and borrowed literal leases
contribute zero. Root-range observations still trace ordinary and combined
reachability and subtract their exact difference; unread mailbox receipts
cannot replace that query.

Unread retired-literal copies retain Message placement and use a zero-free
admission, so the copy can remain Fragment. Minor retains Old cold records
without tracing them as ordinary roots. Production age, literal-release,
binary-vheap and queue-placement paths require combined runtime qualification;
exact arbitrary Old exclusion queries retain their reachability semantics.

Stopped collection receives the sealed per-root placement projection and the
original selected carrier receipts separately. Exclusive attribution uses the
same ordinary and combined reachability difference, including selected attached
allocations no longer reachable from a payload. Retained off-heap and
signal-held ordinary allocations keep Fresh Fragment placement outside the
mature prefix; ordinary on-heap and matched cohorts follow actual incorporation.
A typed literal Area support binding is the narrow exception. Flat merge can
co-age that same binding with a live heap head while the original carrier
retains its generation-qualified receipt. Its immutable external graph has no
Young process children. The binding therefore follows ordinary Minor, Full and
Hibernate age transitions while preserving its Fragment placement and source.
The existing retained-cold mark identifies this typed case; other zero-charge
records do not receive the exception. Its ordinary semantic stock and binary
credit remain zero. Replacement
receipts publish through the original carrier seats with the collection commit.
Focused controls cover repeated Minor, Full and Hibernate with attached tuple
and float allocations unreachable from a message payload, followed by exact
observation through the refreshed original carrier. Direct callers without a
sealed placement inventory retain their supplied range exclusion. Ordered
queue-mode conversion now uses its admitted Inbox marker, bounded lane scan,
and same-owner or complete-root copy/reclassification path. Process, Scheduler,
direct-kill and Fiber controls cover source ordering, refusal and terminal
precedence. The integrated runtime cut and complete map/cold accounting remain
open.

The observation's young survivor length comes from the committed stock,
including the original direct mature prefix and selected cold survivor slots.
Growth preserves their original ages, fresh appends leave the mature prefix
unchanged, and successful collection publishes the new stock and prefix.

The scheduler installs a process's current young occupancy, logical BEAM-stack
words, and limit on context-in, then clears them on context-out. DREAM keeps the
Y stack in separate Rust storage, but capacity checks still charge its slots,
one saved continuation word per Allocate frame, and the selected OTP heap/stack
guard against the same logical block. The stack quantity changes at frame
boundaries; term allocation reads it in O(1). The heap seeds occupancy from
the committed census, whose documented family omissions remain.
A combined request that ends exactly at the limit fits.
Crossing the limit requests an early yield so collection can run at the slot
boundary. Ordinary builders do not yet keep that count fresh throughout
arbitrary Rust BIF construction. The selected Sequence continuation instead
checks each sealed list/integer group through its exclusive running
destination. Its first checked publication interval observes the original
qualified young occupancy once, preserving the installed cap, stack, sticky
pressure and maximum pending request. Successful appends advance that same
slot count by the complete plan quantity. A physical moving install refreshes
from its committed owner, without inventing an executed collection or changing
semantic allocation age. Other context operations invalidate the interval.
Normal groups do not rescan cold records, and unrelated or off-VM heap
construction never updates this budget.

`request_young_capacity` is the instruction-boundary half of that contract.
`Allocate`, `AllocateHeap`, and `TestHeap` call it before advancing. A shortfall
records the combined reservation and yields at the unchanged instruction; an
Allocate frame has not opened yet. The scheduler owns the complete mutable root
set. The collection transaction resizes the logical block to fit
the remaining live heap, current or requested stack, guard, and requested heap
words, then dispatch retries the instruction.
The pinned OTP heap-size table drives growth, and exact table entries remain
unchanged. `OtpHeapGeometry` models observable heap occupancy and limits,
charging interpreter stack words against young occupancy (`young_used + stack_used`)
and total heap size (`young_limit + old_limit + fragment_words`). A
reservation on a fresh empty heap uses the full-sweep resize path, so it does
not invent an old generation or increment `minor_gcs`. The prospective young
heap block also participates in `max_heap_size` enforcement before construction;
a large reservation cannot defer the limit check until after it has allocated.

Parked BEAM system collections use the same max-heap accounting as running
collections. The scheduler admits the original executed-GC replies before
collection, preserves their request roots on admission refusal, and applies the
limit to the stopped inventory. A limit kill marks the target exiting before
publishing the executed collection's `true` reply, then drives the common
`killed` exit after restoring the resident lease. Running and parked checks
consume the same original-generation quantities and prospective block charge
from the collection result. First-refused-phase admission and complete cold
occupancy remain unfinished.

### Collection cost is a resilience property

Collection executes synchronously while the resident is stopped, and its
semantic OTP reduction charge is settled at completion. Its wall time still
delays work that depends on the scheduler thread, including timers and sibling
processes.

Ordinary Minor preparation and traversal are bounded by the actual roots and
Young allocations, with shallow qualification of Old coordinates. Unreachable
Old storage remains until Full or Hibernate. Exact caller-requested root
attribution can require a separate Old graph trace; those query marks do not
drive Minor forwarding or retirement. Full and Hibernate retain complete graph
traversal. Combined runtime behavior, accounting and performance remain to be
qualified against the pinned OTP and original workloads.

## Resource cleanup

The selected RegionSet retires unreachable resource ownership as part of its
collection transaction. Resource cleanup follows the RegionSet's exact
ownership and final-reference retirement; the old term drop callback is gone.
Explicit close remains available for scarce resources.

## Statistics

`GcStats` reports kept and reclaimed machine words per pass, attributed to the
generation that allocated them. The selected RegionSet counts cons cells as
two words and process-owned boxes by their shallow physical footprint.
Nested boxes are accounted for at their own allocation sites.

`gc_cost` implements OTP's floor, proportional formula, and `INT_MAX` ceiling.
`GcAccounting` aggregates ordinary completed collections and semantic reclaimed
words for `erlang:statistics(garbage_collection)`. Minor reclamation includes
actual promotions in the surviving total. OTP's `erl_gc.c` passes that same
reclaimed quantity to the ordinary GC end trace; its failed Minor before a
Full reports zero. The separate Hibernate path emits neither that ordinary
end trace nor an update to this statistic.

The same semantic heap geometry selects allocation pressure, incoming message
fit, collection sizing, and max-heap admission. Physical reserve stays with
the RegionSet owner. Ordinary collection reductions use the marked semantic
young survivors and
actual promotions, plus OTP's separate resize charge. The semantic geometry
tracks the deferred full-sweep growth request and sizes the prospective block
before max-heap admission. Physical `GcStats` remain diagnostic counters.

Hibernate reductions use a separate receipt. The
`RegionSetGcCommit` projects the semantic post-collection heap, removes the
selected excluded roots, and adds the stopped stack plus reserve from the
original collection capacity before calling `gc_cost(final, final)`. The
scheduler supplies the actual stopped stack for `hibernate/0`; `hibernate/3`
uses OTP's retained `CP_SIZE` sentinel word after discarding the caller stack.

### Construction allocation accounting

`ProcessHeap::committed_allocation_words(&self) -> u64` and `ProcessTermScope::committed_allocation_words(&self) -> u64`
report the cumulative semantic BEAM allocation words committed by process term construction. This counter
directly powers OTP's `call_memory` trace profiling and `tprof` allocation accounting.

Accounted quantities represent exact OTP 29.0.5 semantic BEAM heap words:
- Cons cells: 2 words
- Tuples: `len + 1` words
- Floats: `FLOAT_HEAP_WORDS` (2 words)
- Normalized bignums: `limbs.len() + 1` words
- Canonical identities (pids, ports, refs): `beam_heap_words`
- Magic references and native resources: 3 words (`ERTS_MAGIC_REF_WORDS`)
- Funs: local funs account `2 + env.len()` words; external funs account 0 words
- Native records: `2 + field_count` words
- Flat maps: empty map (0 pairs) accounts 3 words (`MAP_HEADER_FLATMAP_WORDS`); `> 0` pairs accounts `4 + 2 * pair_count` words
- Flat map point updates: replace accounts `3 + pair_count` words (sharing the keys tuple); insert accounts `4 + 2 * replacement_pair_count` words; remove accounts 0 words if empty else `4 + 2 * replacement_pair_count` words
- Direct binaries:
  - Match contexts and extracted sub-binary slices: 5 words (`ERL_SUB_BITS_WORDS`). Synthetic backing binaries staged for match contexts charge 0 words to avoid double-counting.
  - Leased/owned binaries (`TermBuildBinarySource::Refc`): inline/heap binaries (`capacity <= 64` bytes) account `2 + bit_len.div_ceil(64)` words (0 if empty); refc binaries (`capacity > 64` bytes) account 8 words (`ERL_REFC_BITS_WORDS`).
  - Active writable binary append: Checked mode accounts 5 words (`ERL_SUB_BITS_WORDS`) for the newly constructed sub-binary; Private mode mutates in place and accounts 0 words.

Preparation, refusal, reused coordinates, module literals, and GC relocation do not contribute to committed allocation words.

### Focused collection observation

The non-default `test-observability` feature exposes caller-thread reset and
take operations for exact collection counters, forwards the term crate's
separate physical-storage observer, and can make the next committed
RegionSet-replacing process term build report one retirement incident. That
one-shot seam changes only the postcommit observation returned to an upper
consumer. Collection counts are recorded after the RegionSet transaction
commits. They reflect the selected collection kind passed to that transaction;
policy escalation before this boundary is not counted by the GC observer.
Root slots are the heap-bearing
mutable slots in a runtime `Rootset`. Immediate slots examined and rejected by
the scheduler never enter the rootset. Slots are counted once at the request
boundary and are not the terms reached recursively from those slots.

Young and old kept and dropped words have exactly the source-generation and
shallow BEAM-word meaning of `GcStats`. Minor promoted words are the surviving
young words transferred to old by a completed minor pass. Major evacuated
words are all surviving young and old words transferred to the fresh young
generation by a completed full sweep. These are physical RegionSet words moved by collection. Taking a snapshot
resets the calling thread's counters; no term contents or addresses are
retained.

Builds without `test-observability` contain neither the caller-thread storage
nor its recording and injection calls. The observation surface does not change
collector policy, root discovery, movement, or reclamation. Stopped
caller-thread snapshots can be combined with
`GcObservationSnapshot::merge_from`; the domain-owned merge uses saturating
field-wise addition and retains no thread or term identity.

All runtime collection entries execute while a scheduler owns the process
heap: ordinary slot-boundary collection, hibernate collection, and taskless
system-task collection. The non-distributed daemon therefore takes this
thread-local snapshot on each stopped scheduler thread and can merge a complete
runtime collection total. Async I/O producers do not own a `ProcessHeap` and do
not contribute collection passes outside those snapshots. Production residency
is fixed, so a process's passes remain attributed to its owner scheduler. A
future owner-granted transfer must end one lease before another owner can
collect the resident. The merged total retains no process identity.

This crate's root-slot total deliberately remains collection-wide: it includes
ordinary running-process, hibernate, and taskless entries. The scheduler owns a
separate `test-observability` snapshot at the ordinary running-process root
assembly seam when a diagnostic needs the X-register, Y-stack, and other-root
composition. Keeping that split in `dreamvm-sched` avoids teaching the collector
about scheduler-specific root categories and prevents hibernate or taskless
roots from being mislabeled as running-process roots.

`GcStats::elapsed` is the wall-clock time for the whole collection transaction.
Hibernate's measured span includes compaction to the minimum footprint, part
of what `erlang:hibernate/3` does.

## Where code lives

`src/heap.rs` holds the `ProcessHeap` state, its accounting and constructors,
`ProcessTermScope` (the struct), the owner-transfer carriers, and the
fault-injection hooks the tests arm. The rest of `ProcessTermScope` and its
result types live in children of `heap`, one per capability:

- `heap/sizing.rs`: OTP's heap-size table, binary virtual-heap policy and
  collection limits.
- `heap/collection.rs`: root-inventory collection, root admission and the
  post-collection refresh. An active Flat merge workspace is lent directly to
  actual collection, retired Area copying or interrupted signal-fold term
  construction with its original category coordinates. TERM validates the old
  sources and refreshes from the actual committed output. Native event-bearing
  builds, owned-message imports and fused owned payload recipes extract the
  same loan from their original root inventory before publication. Other
  raw-slice refreshes restart Flat merge proof and cannot preserve a subset
  established for different operands.
- `heap/scope_build.rs`: term, cons, tuple, record and writable-binary builds.
- `heap/scope_install.rs`: installing module literals, owned terms, cohorts and
  fragments.
- `heap/scope_detach.rs`: detaching owned terms, cohorts and exit fanouts.
- `heap/scope_map.rs`: map update points, semantic pairs, snapshots and
  portable hashing.
- `heap/scope_read.rs`: term reads, projections, pins and provided
  stacktraces.
- `heap/owner_transfer.rs`: owner-transfer storage and restore validation for
  resumable scope sessions.

The `*_tests.rs` files beside them are the former inline test modules of
`heap`; their module paths are unchanged.

## Dependencies and exclusions

The only runtime dependency is `dreamvm-term` at layer 4. Higher layers own
scheduling, root gathering, process limits, message copying, and accounting
integration.

This crate does not own:

- atom lifetime;
- cross-process copying or off-heap retention stores;
- VM-level resource caps or hostile-tenant isolation;
- concurrent or incremental collection;
- JIT stack maps.

## Verification

Run the selected default collector and its focused root authority tests:

```bash
cargo test -p dreamvm-gc
cargo test -p dreamvm-gc --doc
cargo test -p dreamvm-gc --test process_heap_region_set_authority
```

Use `just gate` for runtime integration changes. Relevant references:

- `docs/decisions/0008-differential-testing.md`
- `docs/decisions/0009-feature-gated-unsafe-performance.md`
- `docs/decisions/0013-narrow-term-representation.md`
- `docs/decisions/0041-separate-execution-words-from-term-ownership.md`
- `docs/design/term/execution-word-holder-inventory.md`
- `docs/stewardship/test-discipline.md`
- OTP `erts/emulator/beam/erl_gc.c`, `erl_vm.h`, and `erl_init.c`

An entirely resident `get_map_elements` selection publishes through a consuming
nonmoving cohort after exact activated qualification and publication-stamped
pin validation. This path does not construct a root inventory or mutate storage,
epoch, or binary accounting. Mixed and imported selections retain the complete
original moving installation path; refusals retain the original batch.

Lexical semantic child fulfillment lends the retained instruction's exact source
and pending nil tail slot from its canonical interpreter holder. The existing
RegionSet projection requalifies the scheduler owner, logical need and source
before assigning that slot last. It performs no heap mutation or movement and
therefore enumerates no complete root inventory. Other semantic consumers keep
their existing complete-root transactions; refusal restores the same admission.

Flat-map point replacement and promotion preserve the remaining native typed-record
tail after charging their added records against it, and back the destination's
already selected vacant descriptor slots through the same resident reserve helper.
Cold capacity and growth choices remain unchanged. The unpublished B5 layout and
its existing allocation accounting include the reserve before publication.

Yielding map snapshot descendant projection uses the same nonmoving lexical
RegionSet resolver with the stopped owner lease and exact current activated
module capability. The caller lends its qualified map source and pending nil
tail; refusal leaves that tail unchanged. No complete root inventory is
needed because this projection neither allocates nor moves owner storage.

Yielding tuple/cons, immutable binary and source-rooted view/context builds may
charge their bounded local tail attempt before inspecting complete source
payloads. Their ordered output scratch includes duplicate cohort results.
Ineligible plans take the ordinary
moving build. A retained miss rechecks its exact publication receipt before
inventory admission; local
roots and the prepared plan remain unchanged on refusal.

Map point installation first lends its exact current-map, key and value roles
to the nonmoving writer. Only the current-map slot and absolute binary totals
publish on success. A miss retains one transient publication-qualified point
receipt; its complete-root handoff rechecks that publication and the original
source words before moving. The interpreter holder remains the durable source
across cancellation or retry, and no partial root inventory permits movement.

Map point removal lends its exact holder map and key to the existing nonmoving
point installer. Its receipt uses the key role for both key and unused value
qualification. A miss retains that same receipt under the stopped lease, then
rebinds both roles to the complete key ordinal before moving installation. No
local word cohort survives owner movement or becomes a separate root owner.

Portable-hash descendants use the session's existing nonmoving fill-and-bind
operation under its exact yielding root and algorithm identity. The pending
frame and need qualify the existing source and nil tail; no complete process
inventory is built for this projection. Allocation refusal retains the pending
need and original charged retry, while collection keeps visiting and refreshing
the same session roots.

Cancelled cohort detach projects inline roles, completed owned outputs and
the lower immutable cancellation sources before execution seats leave their
session. The cancellation owner has no root visitor or resume API. It retires
each role and output independently after the caller's resident scope ends,
preserving the first incident while releasing the remaining sources.

Persistent-term writes select forced literal copying on that same cohort
session before bounded child work. The original traversal carries the purpose
through immutable child detachment and final sealing, discarding inherited
module and global origin sidecars for the new key/value area. Ordinary cohort
detachment preserves its original immutable origins. No collection policy or
root inventory changes at this boundary.

### Collection allocation evidence

The diagnostic observer records scalar physical B5 requested bytes before
root-vector copying, while the validated candidate and collection workspaces
coexist, immediately after publication, after original backing retirement, and
after coordinator accounting. Ordinary builds omit the observer. Its isolated
real-bytecode lifetime consumer uses fixed observation storage and allocator
totals to bound intervening scope-born requests, including scratch freed
between samples. Doubling gross requests covers realloc overlap conservatively;
this is not an exact peak or RSS. Phase net totals describe requested-byte
retention, while B5 source and candidate subtotals exclude shared external
backing and other carry-in owners. Detached output remains independently held
after VM death and its later retirement closes the measured lifetime. These
observations do not establish a population threshold, backlog envelope, or a
post-collection shrink ratio.

Slot entry arms the young allocation cap from the exact heap's young policy
limit and committed contiguous occupancy. The term owner maintains this
selected-family census at publication boundaries, so slot pressure and the
ordinary heap snapshot use the same stock without a fresh cold-record walk.
Fragment-placed words stay outside contiguous fit. Collection decisions retain
the complete ordinary observation, including cold allocation pressure.

Cold record allocation pressure uses checked occupied typed payload-enum
seats, excluding vacant reserve, slot metadata and direct regions. This is
the actual enum seat extent, independent of the selected payload family. The process heap
retains the occupied-word baseline from its last successful collection. New
record words above that baseline request the ordinary complete-root collection
boundary when they exceed the existing young heap limit. Failed collection
preserves the baseline; successful collection rebases to survivors, so fully
live cold storage does not repeatedly request collection. Relocation alone
creates no debt, and BEAM heap sizes and semantic profiling remain unchanged.

Writable construction can attempt its current writer append using one exact
lexical source pin. Its consuming single-pin root combiner validates the pin
before allocating exact root scratch; it needs no temporary pin vector. The local attempt cannot move the owner and settles binary
usage only on commit. A miss returns the same tail to complete inventory
admission; no selected bytes or writer epoch are replayed.

Activated stateless literal arguments first attempt borrowed original-origin
reuse under the exact module and destination term lease. Every selected root,
including duplicate ordered roles, retains the original public-root, backing
and Flat/HAMT lineage qualification. No import source or grouping owner is
constructed when all selected origins already survive in the destination.
Qualification and origin lookup work is charged before output admission;
publication revalidates the same destination owner. Missing origins preserve
the original request for the existing prepared import and inventory fallback.
The result remains the canonical opaque argument publication cohort.


Binary matching stages ordered results through the canonical graph transaction
without constructing a disposable aggregation tuple. The cohort plan seals the
complete output forest, including duplicate and standalone existing-root
outputs. Resolution admits the ordered output scratch before destination writes.
Fitting refusal retains its cardinality and source plan; moving installation
validates reachability from all outputs. The existing heap accounting and root
rewrite commit once. Only the opaque completed cohort fills the generation,
current IP and count-qualified unpublished holder suffix, followed by ordinary
same-IP replay. Single-result builders and consumers retain their existing law.
Ordered cohorts support existing source pins and imported owned or module
literal roles. Fused installation reserves output custody before the heap
commit and transfers every selected output into the completed cohort. Native
startup uses this path to publish its dictionary bucket roots together;
admission custody remains retained through dictionary installation. Match
contexts remain immutable.

The real inbox lifetime consumer also retains a nested map and its canonical
Fragment binary manifest across a transient graph's ordinary full collection.
After the transient frame is removed, another full collection must reduce live
words without growing physical requested candidate backing while the receiver
remains alive. Full retains its admitted young/cold reserve; this test records
that floor rather than requiring hibernate compaction. The
same retained graph then drains into a detached owner. Scope-born cumulative
usable allocation balances only after that final owner dies. This is an exact
lifetime and live-root decrease law, not a shrink ratio, population budget, RSS peak, or
allocator-wide floor. The fixed phase observer records the last complete full
collection before each real receive boundary, including allocation-pressure
collections during construction.

Running and parked BEAM on-heap Full checks retain qualified precollection
occupancy, unused space in both original blocks, and the prospective young
block rounded through OTP's heap table with the process minimum heap floor.
The original process's semantic capacity history supplies unused space. The
base already charges stopped stack and guard words once; the shared GC helper
subtracts them from unused young space. A successful Full replaces both the
running allocation cap and semantic capacity from the original occupied
generations and stopped stack, then
applies the undoubled surviving need, complete allocation reservation and
shrink rule. The collection input retains stopped stack and guard separately
from the existing combined reservation, which already sums the requesting
stack, guard and allocation. The original GC_TEST additional need survives
separately, so a changed current stack requires no guessed subtraction. Physical
B5 backing reserve remains independent of those logical capacities. It cannot
delay the next original heap check by doubling the surviving live need.

Minor checks charge original young occupancy, the existing or potential old
block and a prospective young block. The original young unused interval,
including stack and gap, participates in the hard max check. Actual destination
sizing instead uses the stopped stack. Potential old allocation and old-space
admission use the original survivor prefix, including objects that tracing
will drop. Direct and qualified numeric and identity ages supply that prefix; post-sweep
promotion counts cannot replace it. Successful Minor semantic sizing follows
the original need and shrink conditions. Both scheduler consumers use the
same transient collection result. Exact mailbox exclusions include integer and
float and ordinary identity shell words once per descriptor while preserving
ordinary shared roots and the
independent binary-payload policy.

Unread literal-copy commits and demanded observation share the original
complete-root owners described under [native literal release and unread
observations](#native-literal-release-and-unread-observations).

The original discarded small-list and boxed-boundary churn controls agree
with pinned OTP after the Full allocation-cap transition. Deferred Full
growth, compatibility with OTP's selected frame reserve, cold and literal
occupancy outside the qualified persistent and Message graphs, shared binary
shells in unsupported map-containing bindings, arithmetic heap-fragment
placement and ordinary-builder capacity freshness remain unfinished.
Original receiver-authored message birth retains Heap or Fragment placement
until the first actual collection consumes it. Qualified direct messages use
the complete copied quantity for strict free-space admission independently
of the physical B5 tail. The original unread-list mailbox control agrees with
pinned OTP without subtracting current mailbox membership from contiguous
capacity. Prepared imports retain Message purpose with or without an on-heap
fit. An absent fit selects Fragment placement; it does not select Ordinary
copying. Both the retained tail and guarded installer consume that same
purpose. Generic Ordinary imports preserve aliases. Remaining cold families,
trace-label literal copying outside the qualified graph and physical cold-
pressure admission remain unqualified. The queue conversion retains its
acceptance frontier and lane cursors across bounded retries; allocation refusal
keeps the original task, while terminal direct kill retires it before source
mutation. Its interaction with binary-vheap pressure remains part of integrated
qualification.
Running PostDispatch and parked BEAM system-task collection admit the original
pre-copy max-heap
quantity using the same mark state and before-exclusion attribution. A refused
phase retains that move-only plan without allocating a destination or rewriting
roots. Accepted trace publication resumes the original plan; only its actual
commit supplies completed statistics. Preliminary Minor admission keeps its
own prospective blocks before Full fallback, rather than combining a Minor
total with Full event fields. Source mutation must remain frozen across a
retained plan; descriptor and root equality alone do not prove that contract.
The running continuation preserves its original slot outcome and post-effect,
while the same source-freeze predicate excludes ordinary mutation. Its own
driver still advances retained work; direct kill discards marks before the
original terminal mutates the source. Captured trace routes and accepted
headers retire through the existing postlease owner. Geometry, off-heap
lifetime and complete allocation quantities remain separately unqualified.
The explicit Minor control with a retained 3000-word list under an 8192-word
limit agrees with the original pinned fallback/refusal oracle. It remains
active beside the first-Minor refusal and ordinary Full controls; these
bounded cases do not establish complete geometry or cadence parity.

Process heap observation carries the actual requested extents of the published
safe core, initialized word/start buffers, typed cold-vector capacity, selected
Fun, NativeRecord and MagicRef payload boxes, and active literal-origin
metadata. A private exact boxed-payload byte total is maintained when cold
records gain or lose custody, so both requested extents and occupied cold
payload pressure remain constant-time observations. Each concrete allocation
is counted once. It excludes
borrowed literal owners, external payload/manifest backing and unpublished
transaction candidates. It is neither allocator usable size
nor a VM-wide memory total. The scalar follows the existing owner-qualified
observation boundary without adding an allocation owner.

Unique heap transfer consumes the original ProcessHeap only after the
scheduler seals its canonical complete holder inventory through ordinary root
admission. Inert custody exposes no mutation or projection. Destination lease
qualification returns the same heap and a nonclone exact-publication receipt.
The receipt alone is not a resident, interpreter or execution-seat certificate.
The upper installer validates all pending custody against the actual heap and
consumes the receipt with the complete interpreter restore. No collection or
BEAM execution runs between heap installation and that consumption. Source queue
rollback stays owned by the scheduler until that installation succeeds.

Bounded cohort-detach custody preserves the original role schema, partial
owned outputs, compound count and lower detach progress. Admission fallibly
allocates the cohort's common state, including its publication, once. Seated,
transferred and cancelled custody move that allocation unchanged. The lower
TERM detach stays in its separately typed seated or transfer wrapper and uses
its original qualification receipt. Cancellation retains both allocations for
post-loan retirement. A standalone lower cancellation is wrapped without an
allocation. The inert transfer carrier exposes no root visitor or publication
operation. Preparation and
restoration join the exact seated heap through ProcessTermScope; refusal
retains the complete source transaction. Whole resident transfer and complete
inventory provenance remain scheduler responsibilities. A budgeted turn advances
the same elementary transaction under one loan, reports physical work even on
refusal, and bounds zero-work transitions by its call allowance. The final
carrier pin is an indivisible publication tail and reports its actual work
separately; a cohort with many active writable carriers can exceed a turn's
remaining allowance.

ProcessTermScope forwards borrowed original-pin transfer and restore
qualification to its canonical RegionSet owner. These empty local custody
receipts retain no heap and authorize no collection or execution.

Owned Fragment import laws retain exact existing roots when the complete graph
fits the original owner. Alias, manifest and binary-vheap checks remain required.
The detached reply law also checks that a subsequent cold-reference mailbox
import preserves original coordinates when fitting and rejects original words
when it actually replaces the owner. These are test
contract corrections; the public import API is unchanged.

The BsMatch fitting join forwards one exact source loan to the canonical term
owner. It charges the original tail commit and retains the original prepared
plan, local roots and publication identity on a capacity miss. Neither the
preparation closure nor the returned miss supplies moving-root authority.

The ordinary single-cons loan forwards original register qualification and
scalar preparation into the canonical nonmoving writer. Committed word and
binary accounting remain the heap owner's responsibility. A capacity miss has
no heap effect and returns to the interpreter's original admission path.

The original tuple loan and sealed tuple results fill fields through the same
YoungCursor primitive before complete-root admission. Committed construction
and binary usage settle through the heap owner's ordinary accounting.
Capacity and callback refusal publish no result and preserve the original
interpreter request for its existing fallback.

A stateless fitting result may enter the existing term-tail transaction through
the original process lender. A miss retains its publication identity, exact
transient-root allocation and resolved recipe in the original invocation.
Whole-owner custody qualifies every retained root against that original
publication before withdrawal and restoration. Its inert carrier projects no
word and cannot install a heap. The normal complete-root fallback still joins
these transient inputs, preserves alias validation and contains retirement on
refusal before the original request can retry.

A same-owner lexical graph copy uses the original source ProcessTermScope and
the receiver's distinct stopped scope. The canonical fitting tail transaction
lends a staged commit only within its lexical callback. Consumption returns
an ordinary root or ordered result cohort and advances only the receiver's
original committed construction accounting. Single-message publication
normalizes either one root or a singleton cohort while retaining its exact
Fragment span and literal-area admissions; other cohort arities are returned
unchanged. Unsupported graphs and capacity misses
leave both heaps unchanged for detached delivery. The scheduler must install
the copied payload and live label in the receiver's canonical inventoried
arrival custody before either loan ends; no collection occurs inside this
boundary and no source storage is attached to the receiver.

The actual send and alias consumers select message copying explicitly. Repeated
nonliteral cons and nonempty-tuple edges produce separate destination objects
through the same prepared tail; ordinary graph copying retains its aliases.
Off-heap message purpose remains explicit without an on-heap fit receipt.
Unsupported message families retain the original detached path. This boundary
does not establish complete cold, literal or zero-word identity copy geometry.

Fitting same-owner sends measure the qualified source without graph staging,
then fill the shared YoungCursor with placement selected from the actual
incoming allocation budget. Measurement has an inline continuation bound and
reuses one continuation along a list spine. The original Task allowance bounds
this lexical attempt. Unsupported graphs, deeper compound nesting and capacity
misses retain the bounded send-detach fallback. The cursor loan publishes only
after actual arrival custody is admitted; dropping it restores the private
tail. A zero-word queue conversion still returns its ordered output cohort,
including a singleton payload, without creating a Fragment carrier.

Queued same-owner on-heap to Fragment conversion uses that lexical copy on a
fit. On a miss, its already expanded payload and separate label stay in an
opaque pending copy while the scheduler admits its complete Process and Task
roots. GC asks Term to stage one grown owner, including the Fragment span,
before a single swap. It then publishes every rewritten root and the normal
binary and construction accounting; the preadmitted Inbox carrier receives
the copied cohort afterward without another fallible heap operation.

`ProcessTermScope::with_young_cursor` serves nonmoving cons, tuple and float
and byte-aligned binary construction through the original `ProcessTermContext`
lender. It preserves existing binary-policy usage and admits new lease credit
before publication, charging construction and physical pressure separately.
It checks the
encode fence before opening the segment writer, commits only a successful
callback and charges the complete cohort once. Capacity refusal drops the
unpublished suffix and retains the caller's original inputs for complete-root
fallback. No collection occurs within the writer loan. Selected ETS bucket copying
uses this same admission and charging boundary, including new binary credit;
there is no separate ETS writer or accounting callback. A measured decoded
result preadmits cold seats through that same segment and retains an ordinary
ProcessBuiltTerm for its original publication partition. A direct-storage miss
reports its actual additional need without inflating logical occupancy; the
running scheduler retains its normal collection and postcollection authority.

An unpublished map-point receipt can lend its original local root slots to
the owning interpreter holder's complete inventory. Root visitation changes
only those slots, not the original publication observation or point recipe.
Moving or collection therefore does not make a stale point installable; the
consumer retains the existing same-publication check and promotion recovery.

The map-update postcollection hook retains the exact unpublished point-root
suffix count separately from operand and semantic roots. Collection rewrites
that suffix in the same category, while candidate workspace refresh receives
only its original operand and semantic prefix. The separate result stays at
its original ordinal; a pending receipt never changes semantic root roles.

The original ProcessTermScope projects a native-record value by definition
ordinal into a caller-owned output root. Source, ordinal and child validation
precede output mutation; non-record and out-of-range cases leave it unchanged.
Name-based language field projection remains a separate operation.

## Qualified Message observations

Ordinary process-heap snapshots use the committed per-object semantic age
and placement stock. Process-info and traced GC starts qualify mailbox and
attachment roots through the existing complete inventory. This removes only
exclusive off-heap heap words and attached binary policy credit, while
retaining shared roots and on-heap Fragment accounting. GC end traces use the
committed collection's corresponding exclusion receipt, so a postlease trace
callback cannot change the observed collection result. Magic-reference backing
joins the same semantic policy receipts and exact exclusions without changing
physical binary scans or `process_info(binary)`. Minor retains existing Old
credit and settles collected Young shells; retained unread Fragment shells
preserve their prior credit until a collection actually moves them.

The ordinary completed-GC wordsize is the collector's semantic reclaimed
receipt. Owning tests reclaim a real old integer and a discarded incoming
integer fragment. The ordinary dynamic repeated-integer message differential
pins every GC-info field beside strict copied-word fit and alias checks. The
adjacent dynamic-float control pins the two-word boxed representation, copied
edge independence and every heap/fragment field. Float generation
transitions and exclusive-root subtraction use the original slot metadata.
The identity controls cover ordinary references and external PID/Port/reference
shells, including mixed reference/float graphs. Complete GC-info rows retain
internal PID/Port zero-word quantities and exact heap/fragment placement.
Identity age and exclusive-root subtraction use the same original slot facts.
Remaining cold, literal and off-heap lifetime geometry is not established by
these controls.

## Native literal release and unread observations

The native persistent-literal owner shares lexical physical relocation through
one complete-root implementation with an optional current-dispatch capability.
A native caller supplies its original root inventory rather than fabricating a
BEAM capability. The accepted task retains its completed Major; relocation
refreshes the original roots and postcollection holders without counting
another GC or settling OLD binary credit.

Unread persistent literal copying uses one Message transaction per original
carrier. A committed message updates the same original import vheap base from
its allocation report. Success and refusal publish the complete roots and
postcollection holders; a refusal retains earlier committed messages and the
scan receipt for the uncommitted message. This preserves the original
arrival-time policy credit; it does not qualify binary pressure timing before
message consumption.
The CLA handler can stop after a successfully copied message crosses its
original raw-unit limit. The same Message writer publishes that prefix and
returns a budget-yield receipt, while the process retains the next unread
cursor. Allocation refusal returns its separate partial-scan receipt. The
post-unread GC-need check runs only after the full frozen message prefix; its
maximum-work decision precedes the first-hit reference scan and exception
clearing.
The original queued carrier retains its committed on-heap or off-heap birth
mode even when it initially has no attached Fragment. Selected-area copies
append their prepared Fragment components to that carrier under one precommit
size check. A carrier receiving its first component reserves matched-fragment
custody before the owner commits. Alias and deferred signals retain their
separate payload and label root categories until actual message conversion.
GC-need visits only eligible on-heap queued carriers and charges
each original or appended hfrag separately; collector retention uses its
separate source for queued off-heap custody. The joined runtime and collector
remap path still requires integrated qualification.

Read-only process-info observation admits the same complete root inventory,
original Inbox range and queue mode. It subtracts only exclusive binary words
from existing policy credit and returns total semantic Fragment storage
separately for memory. It neither rewrites roots nor runs a postcollection
refresh. In particular, physical OLD BinRefs created by literal relocation do
not acquire policy credit merely because an observer visits them.

Unread on-heap messages keep attached Fragment words visible in `mbuf_size`,
while their Inbox-exclusive Fragment BinRefs do not contribute to the observed
process binary credit. The same complete Inbox range selects this attribution
for both queue modes. Off-heap queues exclude their exclusive words and binary
credit across placements; on-heap Heap carriers and resident-shared aliases
stay visible. The query does not change the original import policy receipt.

Ordinary off-heap arrival already settles import credit before Inbox
publication. The generic run-loop pressure check reads that stored policy
counter directly. These release and observation controls do not qualify
low-minimum-binary-heap pressure timing or its interaction with queue-mode
conversion. They do not establish a pressure bug or select receive-time
activation.
