# Slice 5b production cutover inventory

Status: in-flight design checkpoint, production authority unchanged

ADR 0049 selects coallocated B5 and amends this inventory. The detailed holder
names remain the 5b cut set. The rejected B4 implementation and tournament
surface are deleted rather than retained as production choices. The 5b
resident mailbox value is heap-only with no dormant attachment arm. A valid
BEAM graph cannot be rejected at a migrated or durable boundary; an exact owner
descriptor must exist before that boundary switches. The cut includes every
reachable running, stopped,
detached, public, literal, metadata, and durable subsystem holder, including
spawn, distribution, ETF, timers, scheduler I/O, ETS, persistent terms, ports,
sockets, native inboxes, resources, configuration, tracing, registries, host
replies, operands, debugger, loader, and code-server state. No generic
`OffHeapTerm`, owning-`Term` carrier, conversion authority, or holder migration
survives for C2. C2 optimizes canonical Fragment sharing, adoption,
integration, chunking, and placement only. Any conflicting candidate,
rejection, attachment-arm, C2 holder deferral, or later-selection row below is
superseded by ADR 0049.

What this inventory forbids is a *surviving* end state: a generic conversion
authority, a sidecar, a mixed-holder process, or an attached mailbox arm that
outlives the cut. It does not forbid the bounded temporary shims ADR 0048
already authorizes during the train: one-way, state-free adapters carrying the
exact `// TEMP_RUNTIME_SHIM(<domain>/<kebab-id>)` marker with a pre-registered
row in `docs/plans/runtime-shim-ledger.toml` naming a concrete `delete_when`,
never inside the heap, root, mailbox, or publication core, and with the ledger
empty at the checkpoint gate. A lane that needs a shim inside that core
escalates instead.

## Outcome

C1 Slice 5b is not currently safe to land as a production cutover. The old
heap, owning term, mailbox, signal, suspension, and public-call authorities
form one connected implementation boundary. Replacing only one part would
leave an owning `Term`, an `OffHeapTerm`, or a second heap authority reachable
from an `ExecutionWord` process.

This inventory records the exact atomic cut from the current implementation.
It supplements the broader
[execution-word holder inventory](execution-word-holder-inventory.md) and the
[term and heap migration design](term-heap-kernel-migration.md). It does not
authorize a sidecar, a mixed holder process, or an attached mailbox path.

No representation selection remains open. ADR 0049 selects the coallocated B5
organization with one eight-byte `ProcessHeap` handle and one 32-byte header as
the sole production owner. The rejected B4 and tournament scaffolding are
deleted. The resident-mailbox packet is historical 5c
evidence only. Its measured two-arm layout does not select a production schema,
and Slice 5b carries exactly `Heap(ExecutionWord)` with no attached tag,
constructor, branch, or size cost. Before Slice 5c may select attachment, it
must remeasure current main and close tracing, quiescence, cleanup, retirement,
reuse, and density.

The production cut remains closed until the selected B5 implementation and
complete holder closure below are functional in one coherent train.

## Exact heap and root replacement

| Current production authority | Exact current storage | Slice 5b replacement |
| --- | --- | --- |
| `dreamvm_gc::ProcessHeap` in `crates/dreamvm-gc/src/heap.rs` | Safe `young: Vec<Term>` and `old: Vec<Term>`, collection policy words, feature-gated `Box<HeapRegions>`, and the zero-sized migration witness | The collection policy plus exactly one thin handle to one `RegionSetOwner`. The vectors, `HeapRegions`, and witness disappear. No optional owner exists. |
| `dreamvm_gc::Rootset` in `crates/dreamvm-gc/src/rootset.rs` | `Vec<Option<&mut Term>>` reused from the category seal | A one-shot mutable `ExecutionWord` view consumed directly by the collector. No owning root list or copied slot-reference list survives. |
| `dreamvm_sched::root_inventory::LegacyRootsetAdapter` | The sole production `Term` consumer of `VerifiedRootCategorySeal` | Deleted. The existing owner-bound V1 adapter becomes the only category-major root scan. |
| `dreamvm_term::execution_word::RegionSetOwner` | Private coallocated B5 owner behind one eight-byte handle, constructible only through proof callbacks | A production constructor and selected placement with owner generation, scope epoch, and nonwrapping `DescriptorSlotGeneration`. Every cold descriptor payload and reference is qualified by those clocks. The proof callback remains test-only and its attachment names do not enter 5b. |
| External manifests | No process-production parallel manifest table exists. `ExternalAttachmentTable` is a lower proof nucleus; Slice 4 co-locates the Fragment backing, manifest, root group, and identity in one private slot payload. | Every occupied 5b descriptor slot contains one complete qualified payload and any exact owner or manifest required by that payload. No parallel storage and manifest vectors, `RegionAttachment`, attachment occupancy, publication guard, or attached receipt enters 5b. |

The safe collector must allocate, project, trace, rewrite, and copy-install the
new word and owner directly. The old arena is rejected by the migration feature
and remains rejected for this packet. A later unsafe backend requires fresh ADR
0009 evidence and cannot preserve `HeapRegions` behind the new owner.

The three 5b clocks are exact and independent. Owner generation qualifies one
`RegionSetOwner` lifetime, scope epoch qualifies one lexical execution or
collection scope, and `DescriptorSlotGeneration` qualifies one cold descriptor
slot lifetime. Slot generation never wraps; exhaustion permanently retires the
slot. Installation makes one complete descriptor payload visible before a
qualified reference can be constructed. Projection revalidates all three
clocks plus payload kind, bounds, object start, and shape. Slice 5c may extend
this neutral slot-generation law only after selecting attachment occupancy from
fresh evidence; it cannot reinterpret the 5b clock as an attachment receipt.

## Exact resident execution holders

These holders are all part of the same process authority. Every term-bearing
field listed here must become an `ExecutionWord` slot or a typed owner in the
same production commit.

| Owner and source | Current term-bearing fields | Required classification |
| --- | --- | --- |
| `dreamvm_interp::ProcessImpl` in `crates/dreamvm-interp/src/lib.rs` | `x_regs`, `y_stack`, `exception`, `pdict`, `yielding_bif`, `pending_apply_fun`, `caught_stacktrace`, and `pending_exception_from` | X, Y, dictionary, caught trace, resident exception, pending exception class and value, and apply continuation use exact mutable word slots. Yielding words live in an interpreter-owned generational slab; the continuation retains only opaque `YieldingRootId` values. Other fields retain their typed zero proofs. |
| `dreamvm_error::Exception` | `value`, `top_frame_args`, `synthetic_top_frame`, `captured_stack`, `top_frame_error_info`, and `provided_stacktrace` | Resident `Exception` uses words. Selected escaped completion uses the distinct `OwnedException`; the default-only `OffHeapException` is not a resident fallback. |
| `dreamvm_error::ApplyFunContinuation` and its `DedupState` and `MergeSortState` helpers | Every retained input, output, accumulator, key, value, fun, map, and merge buffer is an owning `Term` | Exact immutable root counts and one complete mutable word enumeration. No continuation may hide a term family behind a trait object. |
| `dreamvm_error::YieldingBifContinuation` implementations | The trait returns mutable `Term` roots. Production implementations live in `dreamvm-bif-erlang`, `dreamvm-bif-jiffy`, `dreamvm-bif-lists`, and `dreamvm-bif-maps`. | Each selected continuation retains only scalar or host-owned state and opaque `YieldingRootId` values. The interpreter slab owns and scans each occupied word. Final results install through the process builder. The continuation stays process-owned and non-`Send`. |
| `dreamvm_error::DeferredMessageBuilder` | The trait returns mutable `Term` roots and a completed `Vec<Term>` plus an `off_heap` Boolean. `DeferredHttpMessageBuilder` is the production implementation. | Exact resident word roots and a typed heap-copy completion. The Boolean and raw term vector disappear. The builder remains process-owned and non-`Send`. |
| `dreamvm_process::ProcessRareState` | `io_opts`, `pending_pdict_writes`, `deferred_message_builders`, `io_reply_waiters`, `introspect_reply_waiters`, and `fiber_park` can retain terms directly or through their named owners. | Resident options, pending writes, and builders use word slots. Reply cells use `DetachedTerm`. Fiber and await state use the explicit classifications below. `ProcessRareState` never owns a RegionSet. |
| `dreamvm_process::SeqTraceToken` and `MsgToken` | The token label is `Term` and a live token is boxed | Resident labels are mutable word slots. Detached token labels use `DetachedTerm`. Identity and numeric fields remain typed scalars. |
| `dreamvm_process::InboxEntry` | `Message { term: Term, token: MsgToken, off_heap: bool }` or boxed `Signal` | The message value uses the closed resident schema. The token follows the same resident or detached ownership. The `off_heap` Boolean is deleted. Slice 5b constructs only `Heap`; Slice 5c may open `AttachedFragment`. |
| `dreamvm_process::Signal` | `Down.reason`, `SystemTask.request_id`, `AliasMsg.msg`, exit reasons, and trace-token labels retain `Term` through the variant or nested owner | Every term-bearing arm is constructed with move-only `DetachedTerm` before admission. Pids, ports, refs, atoms, flags, and deferred-builder ids remain typed. Procedural detachment is deleted. |

`Task` contributes no second lifecycle or heap authority. Its only arbitrary
term owner is `ProcessImpl`; the remaining task fields keep the current
identity and metadata zero proof.

### Cold process and synchronous handoff closure

The summary `ProcessRareState` row is not permission to treat its nested
owners as opaque. These are the exact nested fields and synchronous return
values that the 5b process conversion must change:

| Current owner or handoff | Exact current term storage | Slice 5b mapping |
| --- | --- | --- |
| `PendingIntrospect` | `items: IntrospectItems` can retain detached keys and resolved values; `reply: IntrospectReply` retains a detached reply cell | Keep pid and ref identity typed. Convert every arbitrary item and reply payload to move-only `DetachedTerm`. Serving consumes the request and fills or routes the reply once; cancellation, requester or target exit, routing failure, and cell drop retire every unconsumed owner once. |
| `IntrospectItems` and `KeyListItem` | `DictionaryKey`, `CheckProcessCode`, `OwnerLayer6`, `KeyListItem::Resolved`, and `KeyListItem::OwnerResolve` contain `OffHeapTerm`; `KeyList` recursively contains those arms | Replace every named arbitrary field with `DetachedTerm`. Snapshot-only enums and scalar keys stay typed. `KeyList` moves its items and cannot clone an arbitrary graph as part of routing. |
| `IntrospectReply`, `ProcessRareState::introspect_reply_waiters`, and `PendingPurgeScan::replies` | `Arc<Mutex<Option<OffHeapTerm>>>`, directly or inside one `(Pid, IntrospectReply)` per purge candidate | The cell contains `Option<DetachedTerm>`. Delivery transfers one owner into an empty cell, take consumes it, readiness inspection does not clone it, and final cell release retires an untaken value once. Every purge reply inherits that law. |
| `ProcessRareState::io_reply_waiters` | `Arc<Mutex<Option<OffHeapTerm>>>` | The same exact detached reply-cell law as introspection. It is not a zero-owner field merely because it contributes no mutable process word. |
| `PendingSystemGc::request_id` | `OffHeapTerm` retained between signal drain, collection, and reply | Move-only `DetachedTerm`; successful reply building consumes it under the receiver destination, while target exit, request cancellation, failed reply installation, and drop retire it once. |
| `PendingSystemCodeCheck::request_id` | `OffHeapTerm` retained until the target scans its live code state | Move-only `DetachedTerm` with the same terminal law. The module remains canonical `AtomIndex`; it is not an arbitrary-term owner. |
| `DistSpawnReplyState::{reply_tag, monitor_tag}` | Required and optional `OffHeapTerm` values retained in the requester cold map, and the state is currently cloneable | Slice 5b uses canonical Fragment ownership or an exact named distribution owner for the complete valid graph. The holder either becomes move-only or uses explicit shared canonical ownership, with reply, disconnect, abandonment, requester-exit, and late-confirmation terminals proved before the cut. C2 may tune that already-correct sharing policy. |
| `TakeMatching::Matched` | Removes and returns `term: Term` plus `MsgToken` from the inbox | Return an owner-bound heap resident value and token under the same exclusive process scope. Its `ExecutionWord` occupies one temporary root slot until the caller either installs or consumes it, so a resume builder cannot collect an unrooted word. The value never becomes detached or outlives the receiver owner. No attached mailbox arm exists in 5b. |
| `MailboxAwaitResolution` | `Matched` carries raw `reply: Term`, `message: Term`, token, and `MailboxAwait`; `TimedOut` carries raw `reply: Term` and `MailboxAwait` | Remove both raw reply fields. A matched heap value remains in its temporary root slot while the consuming `MailboxResumeRecipe` runs under `ResumeContext`; timeout and interruption invoke the same recipe without fabricating a raw term. `StillWaiting` retains the exact installed recipe. Every terminal consumes or drops it once. |
| `ExitDelivery::Trapped` | Returns a constructed `msg: Term` and token before mailbox insertion | Construct the exit tuple with the receiver builder and retain its heap word in a temporary root slot with the token. Publication consumes that typed value at the original signal position. Build or publication failure leaves no owning `Term` and retires detached inputs once. |

`PendingPurgeScan` otherwise retains module identity, pids, booleans, and reply
lifecycle state only. `PendingSystemGc` and `PendingSystemCodeCheck` otherwise
retain pid or atom identity. These scalar fields need no execution root and do
not weaken the detached terminal laws above.

Slice 5b disables every generated route and removes owning-term native
admission. Every reachable native completion, materialization, frame, spill,
continuation, or retained value still crosses the holder cut to execution words,
canonical Fragment, or an exact named owner; no owning carrier survives merely
because execution is disabled. The legacy product tag is rejection-only. The
new runtime statepoint and generated product remain unconstructible until after
C1, completed C3 with production `RunLease`, the minimum C5 packet, and the
VM-local service binding proof.

## Exact transfer and suspension holders

The word cut cannot leave a raw owning result at a stop, queue, or thread
boundary. The following current owners are therefore Slice 5b, not C2 cleanup.

| Boundary owner | Current storage | Slice 5b storage and terminal law |
| --- | --- | --- |
| `dreamvm_process::StagedEntry`, `StagedSignal`, `StagedMsgToken`, and `StagedSeqTraceToken` | Messages, reasons, request ids, and token labels use `OffHeapTerm` | Move-only `DetachedTerm`. Drain consumes it into receiver heap copy before resident publication. Drop or rejection retires the unique owner once. |
| `dreamvm_resources::CrossSchedSignal` and `StagedToken` | `Send.msg`, installed token, monitor-down reason, exit reason, system-task id, introspection result, and code-check module use `OffHeapTerm` | Every arbitrary term uses `DetachedTerm`. Identity-only and control variants remain unchanged. Migration may move the whole process owner but never a bare execution word. |
| `dreamvm_process::TrapFuture` and `dreamvm_error::NativeOutcome::Trap` | A `Send` future resolves to `Result<Term, Exception>` | One `TrapCompletion::Resume(Box<dyn ResumeRecipe + Send>)` arm. Owned terms and exceptions remain inside the consuming recipe. Completion, cancellation, stale re-entry, process exit, and drop each consume one terminal. |
| Trap producers | The central macro path, resources native-trap path, scheduler code service, dirty Rustler path, fiber registry, port operations, and manual BIF traps all produce the old future result | All compile against the new central completion protocol. A compatibility conversion from raw `Term` or `OffHeapTerm` is forbidden. |
| `dreamvm_error::MailboxAwait`, `MailboxAwaitContinuation`, and `dreamvm_process::MailboxAwaitState` | A `FnOnce` accepts `MailboxAwaitEvent::Message(Term)` and returns `Result<Term, Exception>` | One process-owned move-only `MailboxResumeRecipe` with zero mutable process-word roots. Match, timeout, and interruption invoke it once under `ResumeContext`; cancellation and exit drop it uninvoked; install and builder failure roll back once. |
| `dreamvm_process::FiberPark::MultiCall` | `replies` and `server_down` contain `OffHeapTerm` | Move-only `DetachedTerm`. Re-park moves the gather. Normal, timeout, interruption, cancellation, replacement, exit, failed installation, and drop consume or retire each carrier once. |
| `dreamvm_process::FiberDeliver` | Eval result, reason, and stacktrace contain `OffHeapTerm` | Eval return owns `OwnedTerm`; eval raise owns class plus two `OwnedTerm` values. Poll consumes them; every non-poll terminal drops them once. |
| `ProcessRareState` reply cells | I/O and introspection cells contain `Option<OffHeapTerm>` behind `Arc<Mutex<_>>` | Exact move-only detached reply ownership. Filling, taking, cancellation, target death, and cell drop have one owner terminal. |

The central `DetachedTerm`, one-arm `TrapCompletion`, `OwnedException`,
`ResumeRecipe`, and `MailboxResumeRecipe` types now exist in source. Remaining
producers must join those exact types rather than emulate them with aliases
around `OffHeapTerm` or restore a second completion arm.
`AttachedFragmentRoot` is not a 5b prerequisite. It may exist only if a fresh
5c decision later selects an attachment schema.

### Central native and interpreter protocol closure

Changing storage without changing the central dispatch protocol would
immediately recreate owning terms at every BIF return. These mappings are part
of the same 5b commit:

| Current protocol | Exact current term handoff | Slice 5b mapping |
| --- | --- | --- |
| `BifFn` and `BifCostFn` | Stateless BIF dispatch and dynamic cost callbacks inspect `&[Term]` | The callback is higher-ranked as `for<'call> fn(&mut NativeCall<'call>, BifArgs<'call>) -> NativeOutcome<'call>`. Cost inspection uses branded arguments or projected scalar facts, never a second raw owning slice. Delete the raw slice aliases and every dispatch shim that reconstructs one. |
| `ProcessBifFn` | Accepts caller pid, `&[Term]`, and exclusive call-scoped `ResidentOps`, then returns `NativeOutcome`; the capability exposes semantic effects and owned observations but no raw table or resident borrow | Use the same branded arguments and outcome with explicit process-effect authority supplied through `NativeCall`. Caller identity stays typed. The callback cannot recover a raw argument slice or retain resident-effect authority beyond the call brand. |
| `EnvBifFn` | Accepts an erased mutable `EnvOps` plus `&[Term]`; dispatch currently materializes owning arguments to resolve the mutable process borrow | Fold the environment authority into `NativeCall` and project `BifArgs` lazily. No owning argument copy or raw slice survives the call. |
| `EtsBifFn` | Accepts caller pid, `&[Term]`, and the ETS registry, then returns `Result<Term, Exception>` | Use branded arguments, explicit ETS capability, and installed return or exception outcomes. Slice 5b converts ETS durable storage to canonical Fragment or an exact ETS owner with a complete scanner, preserving table semantics for every valid graph. C2 may tune storage policy only. |
| Capability-gated `RustDoubleFn` | Accepts `&[Term]` and returns `Result<Term, Exception>` when the VM enables the test-double capability | Convert registrations to the same branded call and installed outcome contract. The capability gate does not preserve the old ABI or permit a scoped handle to escape. |
| Generated `RustlerDirtyBifFn` | Accepts `RustlerDirtyDispatch` and `&[Term]`, and returns the old `NativeOutcome` from generated dirty entry code | Keep it explicitly rejected with every generated native entry under the migration feature. It converts only in the native statepoint vertical; 5b adds no compatibility shim. |
| `NativeOutcome::Return` and `NativeOutcome::Except` | Own `Term` or resident `Exception` across dispatch | Return a scope-bound installation result or resident exception whose word fields were built through `NativeCall`. The dispatcher installs it before the call brand ends. Neither arm can contain `Term`, `OffHeapTerm`, `TermRef`, or a bare `ExecutionWord` that escapes its owner. |
| `NativeOutcome::Yielding` | Owns a trait object whose implementations retain `Term` roots | Keep the process-owned non-`Send` continuation with opaque `YieldingRootId` values. The interpreter-owned slab supplies the exact occupied count and complete mutable word enumeration. Installation and replacement occur under the process authority. |
| `NativeOutcome::ApplyFunCall` | Moves `ApplyFunContinuation` with owning term fields plus typed execution metadata | Convert all continuation fields to exact resident words and keep bytecode or native execution metadata typed. The outcome and `InterpError::ApplyFunRequested` move one continuation; neither clones it nor detaches resident words. |
| `NativeOutcome::AwaitMailbox` | Moves `MailboxAwait`, whose continuation consumes and returns raw terms | Move identity, deadline, scan, and cleanup data plus exactly one `MailboxResumeRecipe`. `InterpError::AwaitingMailbox` installs that recipe once; `MailboxAwaitContinue` re-parks the already-installed state and carries no second owner. |
| `YieldingBifStep::Complete` | Returns `Result<Term, Exception>` from a retained continuation | Resume under the process call context and complete as an installed result or resident exception before the continuation is dropped. The step carries no raw owning result across the handoff. |
| `DeferredMessageBuildStep::Complete` | Returns `Vec<Term>` plus an `off_heap` ownership Boolean | Return one typed completed-message batch whose 5b entries are heap-built resident words. Consume it into the reserved inbox positions in order. Delete the raw vector and Boolean; no attached entry is constructible unless 5c separately selects it. |
| `InterpError::Exception` | Carries resident `Exception` with owning term fields | Carry the converted resident exception with exact word enumeration. Scheduler injection, catch handling, process exit, and replacement stay under the same process owner. Escaped async errors use `OwnedException`, never this arm. |
| `InterpError::Trapped` | Carries a future returning `Result<Term, Exception>` | Carry only the future returning `TrapCompletion`. Scheduler completion validates re-entry and consumes its sole resume recipe, including any owned payload, into the process builder. |
| `InterpError::ApplyFunRequested` | Carries the owning continuation from `NativeOutcome::ApplyFunCall` | Move the converted word-bearing continuation and typed execution metadata into `pending_apply_fun` under one owner. Every sentinel, tail, nested, failure, and exception handoff uses that same representation. |
| `InterpError::{AwaitingMailbox, MailboxAwaitContinue}` | Installs or re-parks raw-term mailbox continuation state | The installing arm moves one recipe-bearing await. The continue arm is identity-only and cannot carry or remint a recipe, word, or detached graph. |
| `InterpError::{Yielded, DeferredMessageBuildYielded}` | Scalar stop records whose associated owning state remains on the process | Retain typed zero-root stop records only after the interpreter slab covers occupied yielding words and the deferred builder covers its direct resident roots. They never become an alternate completion carrier. |

All direct, process-aware, intercepted, higher-order, resource, port, and
manual dispatch sites must match the same exhaustive `NativeOutcome<'call>`.
No uncommon arm may translate through `Result<Term, Exception>` or rebuild a
temporary `Vec<Term>`.

## Fragment and family closure

Slice 4 and Slice 5a are necessary but insufficient:

- `LocalFragmentBuilding`, `SealedUniqueFragment`, and
  `SharedImmutableFragment` prove the local
  tuple, cons, finite-float, canonical-bignum, VM-local `Ref`/`Port`/`Pid`,
  self-describing NativeRecord, structurally sealed flat-map, and validated
  Binary/BitBinary, Resource, and MagicRef lifecycle
  precursor. The
  shared branch is one-way safe `Arc` ownership,
  publishes complete root-capability batches pairing the exact owner with each
  `RootId`, rolls back partial preparation, and gives final-owner drop the sole
  retirement authority. A nonempty manifest containing Binary, Resource,
  and/or MagicRef
  entries can also enter the private
  heap-copy transit. The historical empty-manifest unique transfer path still
  ends at an attachment candidate. That private heap-copy transit can copy
  the portable-immediate, tuple, cons, finite-float, canonical-bignum,
  VM-local `Ref`/`Port`/`Pid`, self-describing NativeRecord, structurally sealed
  flat-map, and joined Binary/BitBinary, Resource, and MagicRef cohort into B5
  while
  preserving a caller-supplied root cohort. Neither path supplies a production
  graph builder, public owner,
  durable holder, exhaustive runtime root join, or receiver consumer.
- The closed `PersistentRoot` precursor consumes one complete shared root
  group into one selected semantic root and one canonical shared owner. It
  preserves the backing's complete root group as one unpartitioned retirement
  cohort, collapses redundant per-root owner capabilities, and admits only i61,
  canonical atom, or nil inline roots. It has no semantic kernel, HAMT node,
  bounded cursor, descriptor, or production consumer. The later store must
  reject sharing that unpartitioned backing across independently replaceable
  keys, values, or entries.
- `RegionSetOwner` can shallow-validate roots, privately attach one unique tuple
  or cons proof, and run the inactive closed-family Fragment copy transaction.
  Its binary precursor captures immutable owners for
  Ordinary, NativeResource, frozen Writable, and Repacked storage, with exact
  accessible-window and retained-charge laws. The private Fragment manifest
  now joins those owners to exact structural loci and the inactive heap-copy
  path reacquires them into fresh B5 support slots. This grants no public or
  production transfer authority.
  Resource entries join the same whole-manifest bijection. The copy path clones
  each distinct locus into one fresh cold `0x87` descriptor and qualified
  `INITIAL` slot without invoking explicit close.
  It still cannot allocate production process objects or install arbitrary
  valid graphs, and no production holder supplies its exhaustive root set.
- Portable immediates, tuple, cons, finite float, canonical bignum, and VM-local
  or ordinary External `Ref`/`Port`/`Pid`, plus self-describing NativeRecord and
  structurally sealed flat-map, have the closed
  Fragment storage and scanner forms used by
  the inactive copy cohort. Local identity payloads retain numeric shells only
  and materialize against the exact same VM. Ordinary External identities use
  a reserved shell joined to one exact same-locus Fragment-manifest owner.
  NativeRecord retains ordered canonical field-name atoms, export, and its
  values-only child range in the existing resident descriptor. The private
  `PersistentMapStore` now admits local identity numeric shells, joined local
  MagicRef shells, joined legacy Resource identities, NativeRecord, and
  Binary/BitBinary through sealed projections. Ordinary and MagicRef reference
  words normalize trailing
  zeros and compare high to low, ports compare by id, and pids compare serial
  then id. Ordinary External identity comparison borrows exact canonical node,
  creation, and numeric metadata from the manifest owner without cloning or
  reconstructing that owner. The MagicRef projection retains its opaque payload only
  through the Fragment manifest and grants the Store no `Ref`, payload, save,
  recovery, or materialization authority. Records match pinned OTP 29 module,
  name, export, arity,
  all-names, then all-values ordering. Only values enter iterative DAG tasks,
  and a deferred descendant rejects atomically. Resource equality uses exact
  Arc allocation identity through an opaque pointer-only projection; the Store
  creates no owner edge or close authority. External MagicRef provenance rejects
  during complete semantic validation before hashing, comparison, or
  publication, and foreign-VM roots reject before semantic work. Binary
  semantics expose only significant bits and length, independent of inline or
  leased representation, offset, or retained backing. The Store's neutral
  full-manifest lease census feeds the generation-bearing B5 HAMT descriptor
  without exposing binary owner or materialization authority.
  A root-only consuming constructor also admits an opaque direct same-VM Store
  as a nested map. The same iterative semantic engine discovers direct Store
  maps and Fragment flat maps at any admitted depth, prepares each transient
  key schedule once, and supplies representation-independent map hash,
  equality, and size. Each immutable Store version owns its ordering lineage:
  Flat versions retain physical ordinals while HAMT versions derive current
  semantic order. It accounts and clears transient
  Store and Fragment edges, prunes nonselected schedules, and reserves the full
  selected two-key graph union before bulk semantic growth is disabled. One transitive census deduplicates
  Store, physical HAMT allocation, and Fragment identities while counting
  independent manifest leases separately. Final nested retirement drains a
  safe consuming HAMT worklist without recursive Store drop. The 64-bit root
  and entry layouts are 40 and 88 bytes.
  A VM-bound scope can now borrow the immutable entries, follow Flat ordinals or
  stably sort a dynamic HAMT schedule with one semantic workspace, and publish
  caller-owned ordered root pairs only after all buffers and comparisons
  succeed. It clones each key and value once, retains no Store or transient
  cache, leaves the default cursor unchanged, and reports
  the retained 24-byte vector control and row payload separately from transient
  capacity. This remains private prerequisite evidence with no public
  iteration, ETF, cross-VM, or production holder consumer.
  The same borrowed-order authority serves a private scope-bound whole-Store
  comparator. It rejects a foreign right Store before length observation,
  compares size without allocation, then compares every representation-owned
  key before any corresponding value. It clones no root or owner and returns only DREAM's
  exact admitted-universe ordering plus detached transient accounting. The
  pinned OTP 29 size, key, then value operator law is preserved without
  claiming OTP exact-mode `cmp_term/2`'s flat-map atom-index shortcut. Public
  comparison, arithmetic ordering, the production `HamtMapStorage` adapter,
  production retained-map input, ETF, production map holders, and cross-VM
  rebuilding remain open.
  The Resource Fragment source remains test-only and inactive; production
  Resource holders and root integration remain open. The private B5
  resource descriptor now retains one exact `ResourceRef` Arc identity under
  code `0x87`; its prepublication and terminal guards contain hostile final
  Drop without invoking explicit close. The inactive private Fragment copy is
  its sole Fragment consumer. It has no 5c, public term, or production
  consumer. The private physical B5 table also admits one cold `0x84`
  MagicRef descriptor that preserves every constructible `Ref` shell and the
  complete payload without invoking save or recovery. Its private Fragment
  carrier and copy join are closed. The private Store consumes only its
  restricted same-VM numeric identity projection; public term, 5c, and
  production holder consumers remain closed. The private dormant Fun boundary
  is closed across structural Fragment validation, Store semantics, B5 copy,
  tracing, relocation, collection, and retirement without callable or native
  authority. Production Fun holders and full map semantic adapters must still
  close before arbitrary execution slots can switch to `ExecutionWord`.

Every transport-specific signal, staged handoff, resume recipe, literal build,
ETF conversion, cross-VM carrier, and durable subsystem holder admitted in 5b
uses canonical Fragment ownership or an exact named owner. Unique carriers stay
move-only. A boundary that semantically requires cloning uses explicit shared
canonical ownership with its complete final-owner and manifest law rather than
an `OffHeapTerm` compatibility wrapper. Public
`OwnedTerm::FragmentRoot(SharedImmutable, RootId)` is the natural shared Rust
boundary, not a hidden VM carrier.

Slice 5b freezes the final shared terminal before any durable owner uses the
type. A non-final explicit shared-owner clone or drop changes only the
shared-owner count and releases no backing or manifest entry. Dropping the
final `SharedImmutable` owner retires the backing and releases every retained
manifest entry exactly once. Failure before promotion releases only entries
already acquired. C2 may optimize sharing, adoption, integration, and
placement under this law, but opens no missing correctness authority.

The descriptor closure is:

| Family class | Required Slice 5b owner form |
| --- | --- |
| Tuple and cons | Flat process storage and compact unique Fragment build, seal, move, and heap-copy install |
| Flat map, fun, and native record | Typed descriptor with either `ResidentChildren` mutable words or one exact immutable Fragment or literal range; structurally sealed Fragment flat maps copy to canonical-at-build resident children through the shared semantic schedule, while private local and external dormant Funs copy complete value metadata and ordered environments into a value-only resident descriptor |
| HAMT map | Detached-only `PersistentMapStore`, independently retireable immediate, Fragment including sealed flat-map and topology-neutral raw-HAMT pair carriers, or direct same-VM nested Store roots, bounded iteration cursor, VM-scoped caller-owned BEAM-order root-pair materialization, immutable Flat physical-order lineage or dynamic HAMT semantic order, one iterative representation-neutral equality and hash engine, canonical B5 resident-map rebuilding, safe consuming final retirement, one transitive neutral storage census, and an owner-local binary-lease generation; production `HamtMapStorage` source-node admission remains open |
| Float, bignum, pid, port, and ordinary reference | Flat object storage with no owning Rust term payload. The private ordinary External identity path retains one exact node-incarnation owner in the Fragment manifest and B5 descriptor lifecycle. |
| Binary, bit binary, match context, resource, magic reference, external identity, and literal | Flat shell plus an exact concrete external lease in the co-located manifest |

No descriptor may contain `Term`, `OffHeapTerm`, `Any`, a callback owner, or a
raw process pointer. A descriptor without a complete scanner blocks the entire
holder cut because any execution slot can contain that family.

## Public and runtime installation

The current `dreamvm_nif::OwnedTerm` is a tuple wrapper around `OffHeapTerm`.
Its `from_raw`, `from_off_heap`, `into_off_heap`, and `into_raw` methods expose
the old owner. `TermRef` still projects a raw `Term`, and `TermBuilder` stores
owning terms in its call arena.

Slice 5b installs the selected facade as one coherent boundary:

| Facade value | Slice 5b contract |
| --- | --- |
| `TermScope<'call>` | Carries the exact VM term context, process, Fragment, literal, and invariant call brand. It is `!Send + !Sync` and cannot be reconstructed from a raw process pointer or word. |
| `TermRef<'call>` | Copyable branded projection of a resident, Fragment, or literal locus. Its owner origin remains private and mandatory for nested projection. It is not an owning term and cannot escape the scope. |
| `BifArgs<'call>` | Retains one resident word slice plus the scope and projects handles lazily. It never materializes `&[Term]` or a vector of wider handles. |
| `NativeCall<'call>` and `TermBuilder<'call>` | Hold the explicit process or call-Fragment allocation authority. Every constructor receives this destination; ambient arena construction disappears. A structural borrow freezes process movement and redirects further allocation to the call Fragment until thaw. |
| `OwnedTerm` | Exactly a portable immediate or an explicit public `SharedImmutable` sealed Fragment root. Promotion consumes one unique root; explicit public-owner clone shares it; installation heap-copies during 5b. Durable VM owners use canonical Fragment or exact named ownership rather than hiding this public value as a carrier. |

The current `from_raw`, `from_off_heap`, `into_off_heap`, and `into_raw`
methods, raw `TermRef` projection, owning `BifFn` argument slice, and ambient
call-arena constructors are deleted together. A public or runtime builder may
consume a portable immediate or sealed owned Fragment, but it cannot mint or
use `AttachedFragment`. Any family whose public conversion is not migrated
must reject before a word or Fragment owner escapes. It may not round-trip
through `OffHeapTerm`.

## Literal, code, and non-native operation closure

Full current and old code-generation binding remains in the later code-lifetime
vertical. That deferral does not permit a code object or helper to retain the
old owner for a list or tuple reached by 5b.

| Current owner or operation | Exact current term use | Slice 5b requirement |
| --- | --- | --- |
| `Operand::Literal` | Holds one `OffHeapTerm` for an atom, integer, literal, nil, or character lowered into an operand | Portable immediates stay inline. Every compound valid graph uses an exact immutable literal Fragment or named literal owner with owner-qualified projection. Missing family coverage blocks the 5b switch rather than rejecting valid bytecode. |
| `Instruction::SelectVal` | Its case table is `Vec<(OffHeapTerm, Label)>`; matching compares a live process `Term` with each detached case | Store every compound case in the same exact literal authority used by ordinary operands. Comparison borrows both live and literal loci under their owners. Dense scalar indices remain typed. Missing family conversion blocks the cut before module publication. |
| `DreamModule::metadata` | `ModuleMetadata::{attributes, compile}` are optional `OffHeapTerm` graphs | Convert complete graphs to module-owned immutable literal Fragments or an exact metadata owner. `module_info` heap-copies the selected root into the caller through its builder. No metadata return may clone an old owner into a process. |
| `DreamModule::records` | Every `RecordFieldDef::default` is an optional `OffHeapTerm` copied when `put_record` creates a value | Convert complete defaults to exact literal roots owned with the defining module. Record construction projects and copies them through the destination builder. Missing family coverage blocks the 5b switch. |
| `Arc<DreamModule>` and code-server current, old, and pending generations | The module transitively owns operands, select tables, metadata, and record defaults; current code binding is only the `Arc` and surrounding tables | Slice 5b moves every transitive arbitrary-term value to exact Fragment or named module ownership. The later code-lifetime vertical makes the code server's generation lifecycle and exact module/literal owner explicit, while a service `CodeBinding` leases that owner and compatible text. Staging, on-load, reload, purge, stale-frame, and shutdown proofs retain no old term owner. |
| Non-native constructors | `Term::cons`, tuple constructors, list helpers, literals, and interpreter/BIF helpers create owning terms, often through ambient arena state | Build flat process words or a unique Fragment through the explicit destination. No migrated constructor returns an owning `Term`. |
| Projectors and matchers | `ReprView`, tuple/list accessors, pattern helpers, receive matching, and binary or record helpers borrow through `Term` | Project through `TermRef` and exact owner origin. Traversal is iterative where depth is unbounded and cannot cache a raw process address across allocation or collection. |
| Equality, ordering, hashing, and formatting | Generic implementations recursively or iteratively inspect owning `Term`, including nested list and tuple children | Operate on scoped resident, Fragment, or literal projections with BEAM ordering and hash semantics unchanged. They allocate no compatibility owner and never infer provenance from address bits. |
| Copy and installation | `Term::copy_into` and family clone paths rebuild or share graph-shaped owners through ambient `Arena` state | Replace every family path with explicit Fragment build or heap-copy installation. Preserve order, sharing, identity reclassification, manifests, and failure rollback without `Term`, `OffHeapTerm`, or a second heap authority. |

## ETF and VM transfer closure

The current `transfer_off_heap_term_to_vm` accepts and returns `OffHeapTerm` and
rebuilds local identities under a destination `VmIdentityDomain`. ETF decode
constructs `Term`; ETF conversion and encoding inspect `Term`. Those are owner
boundaries, not leaf utilities that can remain unchanged after list and tuple
storage moves.

During 5b, ETF decode and cross-VM conversion of every valid compound graph
build a canonical Fragment under the destination factory or heap-copy directly
under an explicit receiver or call scope. Encoding and `dream_to_etf`-style
conversion borrow a `TermRef` or owned Fragment root with its exact projection
origin. Same-VM transfer may move an eligible unique Fragment; cross-VM
transfer reclassifies local pid, port, ref, fun-creator, magic, resource, and
manifest leases and never reinterprets source backing as destination backing.

Slice 5b deletes the general `transfer_off_heap_term_to_vm` bridge. Every graph
converts its complete Fragment and manifest before destination admission, queue
insertion, module publication, or ETF-visible handoff. Returning an
`OffHeapTerm` wrapper around the new graph, partially rebuilding into old
nodes, and converting after publication are all forbidden.

## Deliberate exclusions

Slice 5b excludes later authority and policy changes, not term-owner
correctness. Spawn intents, timers, distribution, ETF, ETS, persistent terms,
sockets, native inboxes, resources, VM configuration, scheduler I/O, public
and host replies, operands, literals, metadata, tracing, registries, debugger,
loader, ports, and code-server retained values all cross to canonical Fragment
or an exact named owner in 5b.

The deferred work is:

- possible 5c selection of a measured heap-or-attached resident mailbox schema
  after complete trace, quiescence, cleanup, retirement, reuse, and density
  proof;
- C2 optimization of canonical Fragment sharing, adoption, integration,
  chunking, and placement under the already-complete holder and manifest law;
- C3 PID admission, boxed resident, queue token, transfer fence, and production
  `RunLease` authority; and
- generated statepoints, service code bindings, and default-off AOT or JIT
  activation after C1, completed C3 with production `RunLease`, and minimum C5,
  plus later collector-algorithm changes.

None may retain `OffHeapTerm`, an owning `Term` carrier, a generic conversion,
or an unconverted durable boundary. Missing family or scanner support blocks
the 5b cut rather than rejecting a valid BEAM graph.

## Atomic implementation order

The coherent production packet must close these dependencies before changing
one holder:

1. Implement ADR 0049's selected B5 coallocation with nonescaping owner-bound
   exact-domain qualification, fallible layout and initialization, provenance,
   stopped relocation, rollback, and exact teardown. Keep the 5b resident
   mailbox heap-only; retain the old two-arm measurement as 5c evidence only.
2. Implement every owner descriptor, external lease join, safe process
   allocator, full scanner, rewriter, and heap-copy installer needed by an
   arbitrary current term family.
3. Implement the unique detached, owned-value, exception, one-arm trap-resume,
   and mailbox-resume carriers with compile-fail ownership tests.
4. Convert every trap, await, signal, staged, cross-scheduler, fiber, reply,
   introspection, system-task, exit-delivery, yielding, and deferred-builder
   producer against those central protocols.
5. Convert `BifFn`, cost inspection, every `NativeOutcome` arm, completion
   step, and corresponding `InterpError` handoff to the branded call facade.
   Delete raw argument slices and old result handoffs.
6. Convert every family constructor, projection, comparison, hash, format,
   match, copy, ETF, cross-VM transfer, operand, select table, module metadata,
   record default, and code-server retained value. Install exact literal
   Fragments or named owners for every valid graph; missing coverage blocks the
   cut.
7. Convert `ProcessHeap`, all interpreter and process holders, the mailbox,
   `Rootset`, collector, spawn, distribution, timers, scheduler I/O, ETS,
   persistent terms, ports, sockets, native inboxes, resources, configuration,
   tracing, registries, public and host replies, debugger, and loader state in
   the same train. Delete `LegacyRootsetAdapter`, the vectors, `HeapRegions`,
   witness, ownership Boolean, detachment procedures, generic `OffHeapTerm`
   conversion, and raw completion constructors.
8. Disable every generated route and remove owning-term native admission. Run
   exact OTP differential fixtures, safe-backend parity, multi-VM isolation,
   stale owner rejection, root category seal, ownership UI, layout, density,
   and accounting evidence.

Until that closure is reviewable and functional, inactive prerequisites may
land only when they remove one named blocker and have no production consumer.
They must not add a second owner, holder, mailbox arm, or manifest table.

## Historical layout evidence

On the supported 64-bit target, the current safe build reports:

| Type | Bytes |
| --- | ---: |
| `ProcessHeap` | 112 |
| `Process` | 800 |
| Private prototype `RegionSetOwner` | 128 |
| `InboxEntry` | 32 |
| `StagedEntry` | 32 |
| `StagedSignal` | 104 |
| `MsgToken` and `StagedMsgToken` | 16 |
| Proof-only `AttachedFragmentRoot` layout | 16 |
| Proof-only direct resident value | 16 |
| Proof-only complete common resident entry | 32 |
| `MailboxAwaitState` | 200 |
| `FiberPark` | 160 |
| `FiberDeliver` | 40 |

The five binary virtual-heap policy words account for the 40-byte increase
from the historical pre-vheap heap. The selected `ProcessHeap` owns them as
one private value and publishes every usage transition by replacing that
complete value. `ProcessFlags` carries no shadow floor. The owner values are
reproduced by the
[RegionSet layout packet](../../perf/experiments/term-region-set-layout.md).
The current process carrier values can be inspected with:

```console
RUSTC_BOOTSTRAP=1 cargo rustc -p dreamvm-process --lib \
  --no-default-features -- \
  -Cmetadata=term_5b_layout -Zprint-type-sizes 2>&1 | \
  rg 'InboxEntry|StagedEntry|StagedSignal|MailboxAwaitState|FiberPark|FiberDeliver'
```

The current-carrier rows are requested Rust layouts, not allocator-rounded
residency or RSS. The proof-only 16-byte value and 32-byte entry rows are
historical candidate observations. They establish no accepted current bound or
schema and do not change production storage.

The historical 5c candidate bound is reproduced separately with:

```console
cargo test -p dreamvm-process --no-default-features \
  --features term-heap-kernel-migration \
  --test resident_mailbox_layout_packet -- --nocapture
```

That packet measured actual queue capacity and requested backing at 10K, 100K,
and one million occupied entries against its historical source state. It
changes no production type and establishes no current 5b or optional 5c bound.
