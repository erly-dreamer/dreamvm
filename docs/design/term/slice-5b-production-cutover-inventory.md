# Slice 5b production cutover inventory

Status: in-flight design checkpoint, production authority unchanged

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

One physical choice still blocks the cut. The independent resident-mailbox
tournament is now closed:

- The current 128-byte `RegionSetOwner` is a semantic prototype. The first
  concrete [placement tournament](../../perf/experiments/term-region-set-placement-candidates.md)
  rejected boxing that owner because it requests 128 empty placement bytes. It
  rejected a 32-byte lazy split because inhabited state needs a second
  structural allocation and raises direct and cold depths to three and four.
  The expanded tournament also rejects compact boxed components and a compact
  fixed backing. The latter passes every numeric limit, but imposes a toy
  object ceiling; adding safe boxed chunks loses bounded depth and O(1) owner
  lookup.
  The selected placement still requires one eight-byte `ProcessHeap` handle,
  no more than 40 requested empty out-of-line bytes, zero empty direct or cold
  backing, no more than one placement allocation, direct and cold access depths
  no greater than two and three, and zero direct-path `Arc` operations. It also
  requires compact fallible backing growth, stable direct addresses outside
  stopped rewrite transactions, and scalable arbitrary-object storage. The
  follow-on
  [storage-kernel tournament](../../perf/experiments/term-region-set-storage-kernel.md)
  retains the current full exact-domain marker and higher-ranked owner scope.
  It retains B4, a separate 32-byte core and unified backing, as the control,
  and B5, a 32-byte header coallocated with all sections, as the leading
  hypothesis. Checked layout and semantic observations do not select either
  candidate. A representation feature split under ADR 0009 is rejected
  because no safe physical fallback satisfies the production structure. No
  current ADR authorizes the raw kernel. The next coordinated ADR 0041
  amendment must explicitly extend ADR 0009's narrow ADR 0013 canonical-kernel
  exception and reconcile the canonical word with separate RegionSet
  ownership. Only afterward may B4 and B5 enter the mandatory Miri, property,
  failure, allocator, density, relocation, projection, and workload matrix.
- The resident mailbox layout tournament selects the direct nested closed enum
  for `Heap(ExecutionWord) | AttachedFragment(AttachedFragmentRoot)`. Its
  proof-only attached root is the exact resident nonowning locator rather than
  a placeholder for later authority. It stores one external word and one
  nonzero attachment generation. The word carries the attachment slot, root
  offset, and kind; the generation closes stale-slot validation before word
  interpretation, and the resident scope supplies the owner. The value is 16
  bytes, the complete common entry including the current token and outer
  variant is 32 bytes, alignment is 8 bytes, and both arms have zero
  queue-entry-to-value pointer indirections and zero placement allocations.
  This matches the current 32-byte `InboxEntry` control at 10K, 100K, and
  one-million-entry backlogs. The
  [resident mailbox layout packet](../../perf/experiments/term-resident-mailbox-layout.md)
  owns the accepted numeric bound and rejected controls. Safe enum niche use is
  measured pinned-toolchain evidence rather than a portable ABI promise. The
  attached handle remains test-only and unconstructible; Slice 5b still
  constructs only the heap arm.

The production cut remains closed until the owner placement and implementation
closure below are complete in one functional packet.

## Exact heap and root replacement

| Current production authority | Exact current storage | Slice 5b replacement |
| --- | --- | --- |
| `dreamvm_gc::ProcessHeap` in `crates/dreamvm-gc/src/heap.rs` | Safe `young: Vec<Term>` and `old: Vec<Term>`, collection policy words, feature-gated `Box<HeapRegions>`, and the zero-sized migration witness | The collection policy plus exactly one thin handle to one `RegionSetOwner`. The vectors, `HeapRegions`, and witness disappear. No optional owner exists. |
| `dreamvm_gc::Rootset` in `crates/dreamvm-gc/src/rootset.rs` | `Vec<Option<&mut Term>>` reused from the category seal | A one-shot mutable `ExecutionWord` view consumed directly by the collector. No owning root list or copied slot-reference list survives. |
| `dreamvm_sched::root_inventory::LegacyRootsetAdapter` | The sole production `Term` consumer of `VerifiedRootCategorySeal` | Deleted. The existing owner-bound V1 adapter becomes the only category-major root scan. |
| `dreamvm_term::execution_word::RegionSetOwner` | Private 128-byte prototype containing `PublicationTargetMarker`, two `DirectProcessSpace` values, and `ColdAttachmentDirectory`; constructible only through proof callbacks | A production constructor and selected placement with the same three-clock and owner-qualified validation law. The proof callback remains test-only. |
| External manifests | No process-production parallel manifest table exists. `ExternalAttachmentTable` is a lower proof nucleus; Slice 4 co-locates the Fragment backing, manifest, root group, and identity in one private slot payload. | Every occupied production slot owns storage and its concrete manifest in one `RegionAttachment`. Slice 5b must not introduce a storage vector plus a manifest vector. |

The safe collector must allocate, project, trace, rewrite, and copy-install the
new word and owner directly. The old arena is rejected by the migration feature
and remains rejected for this packet. A later unsafe backend requires fresh ADR
0009 evidence and cannot preserve `HeapRegions` behind the new owner.

## Exact resident execution holders

These holders are all part of the same process authority. Every term-bearing
field listed here must become an `ExecutionWord` slot or a typed owner in the
same production commit.

| Owner and source | Current term-bearing fields | Required classification |
| --- | --- | --- |
| `dreamvm_interp::ProcessImpl` in `crates/dreamvm-interp/src/lib.rs` | `x_regs`, `y_stack`, `exception`, `pdict`, `yielding_bif`, `pending_apply_fun`, `caught_stacktrace`, and `pending_exception_from` | X, Y, dictionary, caught trace, resident exception, pending exception class and value, apply continuation, and yielding continuation use exact mutable word slots. Other fields retain their typed zero proofs. |
| `dreamvm_error::Exception` | `value`, `top_frame_args`, `synthetic_top_frame`, `captured_stack`, `top_frame_error_info`, and `provided_stacktrace` | Resident `Exception` uses words. Escaped completion uses the distinct `OwnedException`; the current `OffHeapException` is not a resident fallback. |
| `dreamvm_error::ApplyFunContinuation` and its `DedupState` and `MergeSortState` helpers | Every retained input, output, accumulator, key, value, fun, map, and merge buffer is an owning `Term` | Exact immutable root counts and one complete mutable word enumeration. No continuation may hide a term family behind a trait object. |
| `dreamvm_error::YieldingBifContinuation` implementations | The trait returns mutable `Term` roots. Production implementations live in `dreamvm-bif-erlang`, `dreamvm-bif-jiffy`, `dreamvm-bif-lists`, and `dreamvm-bif-maps`. | The trait and every implementation expose exact `ExecutionWord` slots. Final results install through the process builder. The continuation stays process-owned and non-`Send`. |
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
| `DistSpawnReplyState::{reply_tag, monitor_tag}` | Required and optional `OffHeapTerm` values retained in the requester cold map, and the state is currently cloneable | Full distributed-spawn storage remains C2. During 5b, reject a reached migrated list or tuple tag before mutating the cold map or sending the distribution request. This cloneable C2 owner cannot adopt a unique Fragment and cannot open shared ownership in 5b. C2 selects explicit shared ownership or removes cloning and proves reply, disconnect, abandonment, requester exit, and late-confirmation terminals. |
| `TakeMatching::Matched` | Removes and returns `term: Term` plus `MsgToken` from the inbox | Return an owner-bound heap resident value and token under the same exclusive process scope. Its `ExecutionWord` occupies one temporary root slot until the caller either installs or consumes it, so a resume builder cannot collect an unrooted word. The value never becomes detached or outlives the receiver owner. The 5b attached mailbox arm is unconstructible. |
| `MailboxAwaitResolution` | `Matched` carries raw `reply: Term`, `message: Term`, token, and `MailboxAwait`; `TimedOut` carries raw `reply: Term` and `MailboxAwait` | Remove both raw reply fields. A matched heap value remains in its temporary root slot while the consuming `MailboxResumeRecipe` runs under `ResumeContext`; timeout and interruption invoke the same recipe without fabricating a raw term. `StillWaiting` retains the exact installed recipe. Every terminal consumes or drops it once. |
| `ExitDelivery::Trapped` | Returns a constructed `msg: Term` and token before mailbox insertion | Construct the exit tuple with the receiver builder and retain its heap word in a temporary root slot with the token. Publication consumes that typed value at the original signal position. Build or publication failure leaves no owning `Term` and retires detached inputs once. |

`PendingPurgeScan` otherwise retains module identity, pids, booleans, and reply
lifecycle state only. `PendingSystemGc` and `PendingSystemCodeCheck` otherwise
retain pid or atom identity. These scalar fields need no execution root and do
not weaken the detached terminal laws above.

Generated native holders are not converted in this packet. The migration
feature must continue rejecting `legacy-owning-term-abi`, `unsafe-jit`, JIT
frames, `UnwoundFrame`, and native materialization stores. The versioned native
statepoint remains `Zero`; `Dynamic` stays unconstructible.

## Exact transfer and suspension holders

The word cut cannot leave a raw owning result at a stop, queue, or thread
boundary. The following current owners are therefore Slice 5b, not C2 cleanup.

| Boundary owner | Current storage | Slice 5b storage and terminal law |
| --- | --- | --- |
| `dreamvm_process::StagedEntry`, `StagedSignal`, `StagedMsgToken`, and `StagedSeqTraceToken` | Messages, reasons, request ids, and token labels use `OffHeapTerm` | Move-only `DetachedTerm`. Drain consumes it into receiver heap copy before resident publication. Drop or rejection retires the unique owner once. |
| `dreamvm_resources::CrossSchedSignal` and `StagedToken` | `Send.msg`, installed token, monitor-down reason, exit reason, system-task id, introspection result, and code-check module use `OffHeapTerm` | Every arbitrary term uses `DetachedTerm`. Identity-only and control variants remain unchanged. Migration may move the whole process owner but never a bare execution word. |
| `dreamvm_process::TrapFuture` and `dreamvm_error::NativeOutcome::Trap` | A `Send` future resolves to `Result<Term, Exception>` | `TrapCompletion::Owned(Result<OwnedTerm, OwnedException>)` or `TrapCompletion::Resume(Box<dyn ResumeRecipe + Send>)`. Completion, cancellation, stale re-entry, process exit, and drop each consume one terminal. |
| Trap producers | The central macro path, resources native-trap path, scheduler code service, dirty Rustler path, fiber registry, port operations, and manual BIF traps all produce the old future result | All compile against the new central completion protocol. A compatibility conversion from raw `Term` or `OffHeapTerm` is forbidden. |
| `dreamvm_error::MailboxAwait`, `MailboxAwaitContinuation`, and `dreamvm_process::MailboxAwaitState` | A `FnOnce` accepts `MailboxAwaitEvent::Message(Term)` and returns `Result<Term, Exception>` | One process-owned move-only `MailboxResumeRecipe` with zero mutable process-word roots. Match, timeout, and interruption invoke it once under `ResumeContext`; cancellation and exit drop it uninvoked; install and builder failure roll back once. |
| `dreamvm_process::FiberPark::MultiCall` | `replies` and `server_down` contain `OffHeapTerm` | Move-only `DetachedTerm`. Re-park moves the gather. Normal, timeout, interruption, cancellation, replacement, exit, failed installation, and drop consume or retire each carrier once. |
| `dreamvm_process::FiberDeliver` | Eval result, reason, and stacktrace contain `OffHeapTerm` | Eval return owns `OwnedTerm`; eval raise owns class plus two `OwnedTerm` values. Poll consumes them; every non-poll terminal drops them once. |
| `ProcessRareState` reply cells | I/O and introspection cells contain `Option<OffHeapTerm>` behind `Arc<Mutex<_>>` | Exact move-only detached reply ownership. Filling, taking, cancellation, target death, and cell drop have one owner terminal. |

The central types named by the selected contract do not yet exist in source:
`DetachedTerm`, `AttachedFragmentRoot`, `TrapCompletion`, `OwnedException`,
`ResumeRecipe`, and `MailboxResumeRecipe`. Their absence is a compile-time
closure blocker, not an invitation to emulate them with aliases around
`OffHeapTerm`.

### Central native and interpreter protocol closure

Changing storage without changing the central dispatch protocol would
immediately recreate owning terms at every BIF return. These mappings are part
of the same 5b commit:

| Current protocol | Exact current term handoff | Slice 5b mapping |
| --- | --- | --- |
| `BifFn` and `BifCostFn` | Stateless BIF dispatch and dynamic cost callbacks inspect `&[Term]` | The callback is higher-ranked as `for<'call> fn(&mut NativeCall<'call>, BifArgs<'call>) -> NativeOutcome<'call>`. Cost inspection uses branded arguments or projected scalar facts, never a second raw owning slice. Delete the raw slice aliases and every dispatch shim that reconstructs one. |
| `ProcessBifFn` | Accepts caller pid, `&[Term]`, and mutable `ProcessTable`, then returns `NativeOutcome` | Use the same branded arguments and outcome with explicit process-effect authority supplied through `NativeCall`. Caller identity stays typed. The callback cannot recover a raw argument slice or retain table access beyond the call brand. |
| `EnvBifFn` | Accepts an erased mutable `EnvOps` plus `&[Term]`; dispatch currently materializes owning arguments to resolve the mutable process borrow | Fold the environment authority into `NativeCall` and project `BifArgs` lazily. No owning argument copy or raw slice survives the call. |
| `EtsBifFn` | Accepts caller pid, `&[Term]`, and the ETS registry, then returns `Result<Term, Exception>` | Use branded arguments, explicit ETS capability, and installed return or exception outcomes. ETS durable storage remains C2 and must reject a reached migrated graph before table mutation during 5b. Converting the callback does not admit Fragment ownership into ETS. |
| Capability-gated `RustDoubleFn` | Accepts `&[Term]` and returns `Result<Term, Exception>` when the VM enables the test-double capability | Convert registrations to the same branded call and installed outcome contract. The capability gate does not preserve the old ABI or permit a scoped handle to escape. |
| Generated `RustlerDirtyBifFn` | Accepts `RustlerDirtyDispatch` and `&[Term]`, and returns the old `NativeOutcome` from generated dirty entry code | Keep it explicitly rejected with every generated native entry under the migration feature. It converts only in the native statepoint vertical; 5b adds no compatibility shim. |
| `NativeOutcome::Return` and `NativeOutcome::Except` | Own `Term` or resident `Exception` across dispatch | Return a scope-bound installation result or resident exception whose word fields were built through `NativeCall`. The dispatcher installs it before the call brand ends. Neither arm can contain `Term`, `OffHeapTerm`, `TermRef`, or a bare `ExecutionWord` that escapes its owner. |
| `NativeOutcome::Yielding` | Owns a trait object whose implementations retain `Term` roots | Keep the process-owned non-`Send` continuation, but require its exact immutable word count and complete mutable `ExecutionWord` enumeration. Installation and replacement occur under the process authority. |
| `NativeOutcome::ApplyFunCall` | Moves `ApplyFunContinuation` with owning term fields plus typed execution metadata | Convert all continuation fields to exact resident words and keep bytecode or native execution metadata typed. The outcome and `InterpError::ApplyFunRequested` move one continuation; neither clones it nor detaches resident words. |
| `NativeOutcome::AwaitMailbox` | Moves `MailboxAwait`, whose continuation consumes and returns raw terms | Move identity, deadline, scan, and cleanup data plus exactly one `MailboxResumeRecipe`. `InterpError::AwaitingMailbox` installs that recipe once; `MailboxAwaitContinue` re-parks the already-installed state and carries no second owner. |
| `YieldingBifStep::Complete` | Returns `Result<Term, Exception>` from a retained continuation | Resume under the process call context and complete as an installed result or resident exception before the continuation is dropped. The step carries no raw owning result across the handoff. |
| `DeferredMessageBuildStep::Complete` | Returns `Vec<Term>` plus an `off_heap` ownership Boolean | Return one typed completed-message batch whose 5b entries are heap-built resident words. Consume it into the reserved inbox positions in order. Delete the raw vector and Boolean; no attached entry is constructible until 5c. |
| `InterpError::Exception` | Carries resident `Exception` with owning term fields | Carry the converted resident exception with exact word enumeration. Scheduler injection, catch handling, process exit, and replacement stay under the same process owner. Escaped async errors use `OwnedException`, never this arm. |
| `InterpError::Trapped` | Carries a future returning `Result<Term, Exception>` | Carry only the future returning `TrapCompletion`. Scheduler completion validates re-entry and consumes owned completion or a resume recipe into the process builder. |
| `InterpError::ApplyFunRequested` | Carries the owning continuation from `NativeOutcome::ApplyFunCall` | Move the converted word-bearing continuation and typed execution metadata into `pending_apply_fun` under one owner. Every sentinel, tail, nested, failure, and exception handoff uses that same representation. |
| `InterpError::{AwaitingMailbox, MailboxAwaitContinue}` | Installs or re-parks raw-term mailbox continuation state | The installing arm moves one recipe-bearing await. The continue arm is identity-only and cannot carry or remint a recipe, word, or detached graph. |
| `InterpError::{Yielded, DeferredMessageBuildYielded}` | Scalar stop records whose associated owning state remains on the process | Retain typed zero-root stop records only after the process-owned yielding continuation or deferred builder is covered by the exact resident scan. They never become an alternate completion carrier. |

All direct, process-aware, intercepted, higher-order, resource, port, and
manual dispatch sites must match the same exhaustive `NativeOutcome<'call>`.
No uncommon arm may translate through `Result<Term, Exception>` or rebuild a
temporary `Vec<Term>`.

## Fragment and family closure

Slice 4 and Slice 5a are necessary but insufficient:

- `TupleConsFragmentBuilding`, `SealedUniqueFragment`, and
  `InTransitUniqueFragment` prove the minimum unique lifecycle for the tuple
  and cons structural proof. The path currently ends at an attachment
  candidate and has no production graph builder or receiver heap-copy
  installer.
- `RegionSetOwner` can shallow-validate a root word and privately attach one
  unique tuple or cons proof. It cannot allocate production process objects,
  trace complete interiors, rewrite words, or install a copied Fragment root.
- Only tuple and cons have compact Fragment storage. Every other family still
  needs its exact owner-level descriptor before arbitrary execution slots can
  switch to `ExecutionWord`.

Every transport-specific signal, staged handoff, resume recipe, literal build,
ETF conversion, and cross-VM carrier admitted in 5b constructs and moves only
a unique Fragment. The one narrow shared use is promotion of a sealed unique
root into public `OwnedTerm::FragmentRoot(SharedImmutable, RootId)`, because the
selected public owner is explicitly cloneable. A completion schema that names
`OwnedTerm` may move that already-promoted public owner, but it cannot promote
or clone on behalf of a transport or C2 subsystem. Promotion consumes the
unique capability and cannot be used as general durable-owner adoption.

The public promotion must also freeze the final shared terminal before C2
relies on the type. A non-final explicit public-owner clone or drop changes only
the shared-owner count and releases no backing or manifest entry. Dropping the
final `SharedImmutable` owner retires the backing and releases every retained
manifest entry exactly once. Failure before promotion releases only entries
already acquired. No C2 durable-owner adoption, `AttachedShared`, integration,
or general sharing policy opens in 5b.

The descriptor closure is:

| Family class | Required Slice 5b owner form |
| --- | --- |
| Tuple and cons | Flat process storage and compact unique Fragment build, seal, move, and heap-copy install |
| Flat map, fun, and native record | Typed descriptor with either `ResidentChildren` mutable words or one exact immutable Fragment or literal range |
| HAMT map | Detached-only `PersistentMapStore`, independently retireable key and value roots, and bounded iteration cursor |
| Float, bignum, pid, port, and ordinary reference | Flat object storage with no owning Rust term payload |
| Binary, bit binary, match context, resource, magic reference, identity, and literal | Flat shell plus an exact concrete external lease in the co-located manifest |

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
| `OwnedTerm` | Exactly a portable immediate or the narrowly admitted public `SharedImmutable` sealed Fragment root. Promotion consumes one unique root; explicit public-owner clone shares it; installation heap-copies during 5b. This does not authorize any C2 durable owner to adopt the shared root. |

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
| `Operand::Literal` | Holds one `OffHeapTerm` for an atom, integer, literal, nil, or character lowered into an operand | Portable immediates stay inline. A reached list or tuple uses an exact immutable literal Fragment and owner-qualified projection. If its full graph cannot be converted, lowering rejects before producing the instruction. |
| `Instruction::SelectVal` | Its case table is `Vec<(OffHeapTerm, Label)>`; matching compares a live process `Term` with each detached case | Store each migrated list or tuple case in the same exact literal authority used by ordinary operands. Comparison borrows both live and literal loci under their owners. Dense scalar indices remain typed. Unsupported conversion rejects before module publication. |
| `DreamModule::metadata` | `ModuleMetadata::{attributes, compile}` are optional `OffHeapTerm` graphs | Convert reached lists and tuples to module-owned immutable literal Fragments. `module_info` heap-copies the selected root into the caller through its builder. No metadata return may clone an old owner into a process. |
| `DreamModule::records` | Every `RecordFieldDef::default` is an optional `OffHeapTerm` copied when `put_record` creates a value | Convert reached lists and tuples to exact literal roots owned with the defining module. Record construction projects and copies them through the destination builder. Reject the module before publication if a required default graph is unsupported. |
| `Arc<DreamModule>` and code-server current, old, and pending generations | The module transitively owns operands, select tables, metadata, and record defaults; current code binding is only the `Arc` and surrounding tables | During 5b, every reached list or tuple is already an exact Fragment or causes pre-publication rejection. C2 and the code-lifetime vertical replace the `Arc`-only generation authority with `CodeBinding` and prove staging, on-load, reload, purge, stale frame, and shutdown lifetimes. 5b does not fabricate the final binding. |
| Non-native constructors | `Term::cons`, tuple constructors, list helpers, literals, and interpreter/BIF helpers create owning terms, often through ambient arena state | Build flat process words or a unique Fragment through the explicit destination. No migrated constructor returns an owning `Term`. |
| Projectors and matchers | `ReprView`, tuple/list accessors, pattern helpers, receive matching, and binary or record helpers borrow through `Term` | Project through `TermRef` and exact owner origin. Traversal is iterative where depth is unbounded and cannot cache a raw process address across allocation or collection. |
| Equality, ordering, hashing, and formatting | Generic implementations recursively or iteratively inspect owning `Term`, including nested list and tuple children | Operate on scoped resident, Fragment, or literal projections with BEAM ordering and hash semantics unchanged. They allocate no compatibility owner and never infer provenance from address bits. |
| Copy and installation | `Term::copy_into` and family clone paths rebuild or share graph-shaped owners through ambient `Arena` state | Replace reached list and tuple paths with explicit Fragment build or heap-copy installation. Preserve order, sharing, identity reclassification, manifests, and failure rollback without `Term`, `OffHeapTerm`, or a second heap authority. |

## ETF and VM transfer closure

The current `transfer_off_heap_term_to_vm` accepts and returns `OffHeapTerm` and
rebuilds local identities under a destination `VmIdentityDomain`. ETF decode
constructs `Term`; ETF conversion and encoding inspect `Term`. Those are owner
boundaries, not leaf utilities that can remain unchanged after list and tuple
storage moves.

During 5b, ETF decode and cross-VM conversion of a reached list or tuple must
build a unique Fragment under the destination factory or heap-copy directly
under an explicit receiver or call scope. Encoding and `dream_to_etf`-style
conversion borrow a `TermRef` or owned Fragment root with its exact projection
origin. Same-VM transfer may move an eligible unique Fragment; cross-VM
transfer reclassifies local pid, port, ref, fun-creator, magic, resource, and
manifest leases and never reinterprets source backing as destination backing.

The general `transfer_off_heap_term_to_vm` bridge remains only for C2-owned
families that cannot contain a reached migrated child. A graph containing a
migrated list or tuple either converts the entire required Fragment and
manifests or fails before destination admission, queue insertion, module
publication, or ETF-visible handoff. Returning an `OffHeapTerm` wrapper around
the new graph, partially rebuilding into old nodes, and converting after
publication are all forbidden.

## Deliberate exclusions

The following remain C2 or later and do not justify widening Slice 5b:

- spawn intents;
- timer, distribution, ETS, persistent-term, socket, native-inbox,
  resource-retained, VM-configuration, and scheduler-I/O durable stores;
- sharing, adoption, integration, and attached mailbox policy;
- C3 PID admission, boxed resident, queue token, transfer fence, and
  production `RunLease` work;
- dynamic generated statepoints, code bindings, AOT and JIT materialization,
  and the replacement unsafe arena.

Their old owners may remain only where no migrated list or tuple reaches them.
Every excluded C2 durable owner must reject a reached migrated graph before
transfer, publication, queue insertion, registry or table mutation, request
send, or externally visible success. It cannot adopt the minimum unique
carrier, promote it to the public shared owner, or retain it under a temporary
5b wrapper. This applies specifically to distributed-spawn tags, spawn intents,
timer messages, distribution events, native inboxes, sockets, ETS, persistent
term, resources, scheduler I/O, VM configuration, any code-generation path
outside the mandatory 5b literal owner while `CodeBinding` remains deferred,
and any ETF or cross-VM adapter that feeds those owners.

The rejection must precede construction of `Term` or `OffHeapTerm` and any
mutation of the durable owner. C2 later selects and proves each subsystem's
exact Fragment authority and reuses the V1a format rather than inventing a
second detached graph.

## Atomic implementation order

The coherent production packet must close these dependencies before changing
one holder:

1. Prove nonescaping owner-bound exact-domain qualification, resolve the
   unsafe-policy posture if needed, and select compact fallible backing
   ownership without preselecting its scope or allocation organization. Then
   implement the already selected resident mailbox physical representation
   without exceeding its accepted layout and indirection bounds.
2. Implement every owner descriptor, external lease join, safe process
   allocator, full scanner, rewriter, and heap-copy installer needed by an
   arbitrary current term family.
3. Implement the unique detached, owned completion, exception, trap-resume,
   and mailbox-resume carriers with compile-fail ownership tests.
4. Convert every trap, await, signal, staged, cross-scheduler, fiber, reply,
   introspection, system-task, exit-delivery, yielding, and deferred-builder
   producer against those central protocols.
5. Convert `BifFn`, cost inspection, every `NativeOutcome` arm, completion
   step, and corresponding `InterpError` handoff to the branded call facade.
   Delete raw argument slices and old result handoffs.
6. Convert non-native list and tuple constructors, projection, comparison,
   hash, format, match, copy, ETF, cross-VM transfer, operands, select tables,
   module metadata, and record defaults. Install exact literal Fragments or
   reject before publishing a module or C2-owned destination.
7. Convert `ProcessHeap`, all interpreter and process holders, the mailbox,
   `Rootset`, and the collector together. Delete `LegacyRootsetAdapter`, the
   vectors, `HeapRegions`, witness, ownership Boolean, detachment procedures,
   and raw completion constructors in that commit.
8. Keep the old arena and every generated native entry rejected. Run exact OTP
   differential fixtures, safe-backend parity, multi-VM isolation, stale owner
   rejection, root category seal, ownership UI, layout, density, and accounting
   evidence.

Until that closure is reviewable and functional, inactive prerequisites may
land only when they remove one named blocker and have no production consumer.
They must not add a second owner, holder, mailbox arm, or manifest table.

## Reproducible current layout evidence

On the supported 64-bit target, the current safe build reports:

| Type | Bytes |
| --- | ---: |
| `ProcessHeap` | 72 |
| `Process` | 784 |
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

The owner values are reproduced by the
[RegionSet layout packet](../../perf/experiments/term-region-set-layout.md).
The current process carrier values can be inspected with:

```console
RUSTC_BOOTSTRAP=1 cargo rustc -p dreamvm-process --lib \
  --no-default-features -- \
  -Cmetadata=term_5b_layout -Zprint-type-sizes 2>&1 | \
  rg 'InboxEntry|StagedEntry|StagedSignal|MailboxAwaitState|FiberPark|FiberDeliver'
```

The current-carrier rows are requested Rust layouts, not allocator-rounded
residency or RSS. The proof-only rows establish the accepted structural
replacement bound below, but do not change production storage.

The selected replacement bound is reproduced separately with:

```console
cargo test -p dreamvm-process --no-default-features \
  --features term-heap-kernel-migration \
  --test resident_mailbox_layout_packet -- --nocapture
```

That packet measures actual queue capacity and requested backing at 10K, 100K,
and one million occupied entries. It changes no production type.
