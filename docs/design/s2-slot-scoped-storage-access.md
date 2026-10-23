# S2: slot-scoped storage access

Status: design for [ADR 0060](../decisions/0060-slot-scoped-storage-access.md)
(Accepted). Date: 2026-10-18. Builds on the
[S1 design](s1-run-lease-custody-proof.md) and
[ADR 0059](../decisions/0059-run-lease-custody-proof.md).

## Outcome

A scheduler slot opens its process's B5 storage once and reads through that
opening until the next movement point. Holder words are qualified when they
enter the opening (one decode, one range test, one exact-start test). Children
reached from a qualified object are range-tested only. Construction checks
capacity once per instruction, writes the words, and publishes the young
length once. The per-instruction gate stack becomes one obligations word that
the dispatch loop tests once. Scheduler phase accounting stops taking a
VM-global lock on every transition.

Three things change, and nothing else:

1. **Storage qualification** moves from per read to per segment (one
   `RegionSetSegment` per `ProcessTermScope`) and per mint (one O(1) check per
   holder word).
2. **Construction** of direct cons and tuple cells writes under the segment,
   with no root admission and no stateless-BIF request object.
3. **Dispatch obligations** fold into one word, and the three-layer
   `take_instruction_action` callback becomes a direct read of resident slot
   request state at the same postlude boundary.

Measured targets, 2026-10-18 attribution, instructions:u per op, tip:

| per op | baseline | tip | S2 target |
| --- | ---: | ---: | ---: |
| B5 source openings, gen_server call | 0 | not counted yet (commit 1) | movements + 1 per slot segment |
| `Weak::upgrade` from term reads, gen_server call | 0 | not counted yet (commit 1) | 0 |
| read-loan layer (M2), ring hop | 4 | 6.4k | under 1.3k |
| read-loan layer (M2), gen_server call | 1.5k | 107.3k | under 22k |
| `is_tagged_tuple` per skipped message (sel) | 0 | 1,629 | under 100 |
| `put_list` rooted build, per cons | ~130 | ~1,505 | under 200 |
| dispatch prologue and postlude, per instruction | baseline prologue | ~400-630 | baseline prologue + one obligations word and one slot-action check |

## 1. Original per-word proof path

Before slot-scoped qualification, each operand read took this path (ring,
gen_server, selective receive and the native host loop all reached it):

```text
interp with_lexical_operand / selected_operand_class   (interp resident/lexical.rs:2461, lib.rs:9291)
 -> ProcessTermContext::with_term_ref / owner_lexical_class
      RefCell<&mut dyn CurrentProcessHeapBackend>     (historical process resident_ops.rs and term_context.rs)
 -> ProcessTermScope::with_term_ref / owner_lexical_class   (gc heap/scope_read.rs:273, :284)
 -> RegionSetOwner::with_owner_term_ref / owner_lexical_class  (term storage/owner_read.rs:138, :157)
      LiveB5Source::open_region_set_detach              (storage.rs:7371)
        live_base_and_layout, read_canonical_descriptor, DirectLayout::reconstruct
        (storage.rs:13626, :21650, :7246: two descriptor validations, six checked Layout::extend)
      validate_decoded_owner_term_in_source -> direct_coordinate   (owner_read.rs:1030, storage.rs:8212)
 -> RegionSetTermRef::class                              (term_ref.rs:881)
      qualified_immediate_term_class: second open, PublicationTargetMarker::validate_domain_liveness
        (Weak::upgrade: one atomic RMW in, one out), CanonicalSmall::new, atom_registry::resolve
        (semantic_source.rs:109-151)
      class_in_open_source: a second direct_coordinate     (term_ref.rs:907-918)
      or semantic_source(): current_vm_wire_identity (a second Weak::upgrade plus an Atom clone)
        (semantic_source.rs:165-198)
```

`RegionSetOwner::with_owner_term_read_loan` (`term_ref.rs:146`) was the
multi-read form, and its own doc comment states the cost model: "Each word is
decoded and qualified at its own read". The source it shares is opened lazily
per loan (`term_ref.rs:52-67`), and a loan lives for one operation.
`try_rooted_cons_build` (`owner_term_build.rs:774`) opens a source up to three
times per cons and admits both operand words as roots. The append it calls
opens again (`storage.rs:11365`).

None of this is required by the contract it implements. ADR 0041's
`region-set-v1` says direct projection "validates range, alignment, exact
object start, and boxed-or-cons shape in owner-local O(1) work. It performs
zero attachment-page or VM-domain work and no lookup, lock, reference-count
operation, allocation, atomic operation, counter update". The `Weak::upgrade`
on every immediate class test is a reference-count operation with two atomic
RMWs, and the eager wire-identity read is VM-domain work. **The current read
path does not conform to ADR 0041.** S2 is mostly a conformance fix; section 6
names the one sentence of ADR 0041 it does amend.

## 2. Invariants S2 relies on

| # | Invariant | Evidence | Holds? | Needs S1? |
| --- | --- | --- | --- | --- |
| J1 | B5 storage moves only through `&mut RegionSetOwner`. | `RegionSetOwner` is one `handle: Option<B5Handle>` (`storage.rs:1944`). Growth, collection and moving installs take the handle out (`owner_term_build.rs:706-711` is one example) under `&mut self`. A scan of `storage.rs` for raw writes inside `&self` methods finds one hit, `prepare_term_build_candidate` (`:12108`), and it writes a fresh draft, not the live allocation. Every other storage submodule is `#![forbid(unsafe_code)]` except `direct_copy.rs`, `flat_copy_size.rs`, `fragment_copy.rs`, and `binary_match_range_evidence.rs`, none of which writes the live owner. The only `&self` interior mutation is a match-context cursor (`bit_position: Cell<u64>`, `storage.rs:836`), which does not change geometry. | Yes | No |
| J2 | One `ProcessTermScope` holds the heap exclusively for a whole dispatcher run. | `ProcessTermScope { heap: &'scope mut ProcessHeap }` (gc `heap.rs:292`), minted by `with_term_scope` (`heap.rs:870`) inside the lease projection (`resident_store.rs:9717`). The slot builds one `ProcessTermContext::new(&mut heap_scope)` per run and hands it to the dispatcher, native entry and fitting-send callback. `ProcessTermContext` holds a typed `ProcessTermScope::reborrow()` in `Cell<Option<ProcessTermScope>>`; the nested scope shares the parent's segment and policy, and a checked guard restores it on normal return and unwind. Higher-ranked read callbacks and purpose-specific result types prevent heap views from escaping. The native host loop and interpreter loans use the same context (`interp lib.rs:18563`, `selected_native_entry.rs:2820`). | Yes | No: the lease already confers `&mut`; the context preserves that typed authority. |
| J3 | The owner's term domain cannot terminalize while its scheduler runs. | Each scheduler `ProcessState` owns one `SchedulerTermLease` (`process table.rs:9703`), which holds a strong `Arc<TermDomainState>` (`term_domain.rs:604-607`). The marker holds a `Weak` to the same state (`term_domain.rs:1244-1249`), and `validate_domain_liveness` is only that `Weak::upgrade` (`:1328`). With a strong count held, it cannot fail. Equality of the two pointers is one compare, already used by `advance_scope_epoch` (`:1550`). | Yes, given one compare at segment open | No |
| J4 | Immediate words are canonical by decode. | `decode_execution_word` rejects out-of-range smalls and atom indexes (`execution_word.rs:876-907`). Atom words are minted only from registry indexes. Reachability already skips registry membership on the same ground (`execution_word.rs:631-632`). | Yes | No |
| J5 | Cold descriptor payloads are qualified at installation. | ADR 0041: "complete qualified descriptor payload installation before a reference can name that slot". Installation and reuse need exclusive owner authority (J1). Per-read `validate()` of BigInt, Float, MagicRef and Fun payloads (`storage.rs:8290-8340`) re-checks immutable bytes. | Yes | No |
| J6 | Heap interiors are valid words of this owner. | Construction admits every stored word (data.md S8), and relocation "rewrites and validates every root and interior" before the swap (ADR 0049). Holder words outside the heap are the only class a missing-root bug can make stale. | Yes | No |
| J7 | VM wire identity is a dynamic observation. | `runtime-operation-costs.md`: "A physical heap loan also does not freeze mutable VM wire identity." Only identity-bearing operations (pid, port and ref compare, hash, format, ETF) consult it. Class tests, tuple tests, element reads and immediate compares do not. | Yes | No |
| J8 | Per-instruction gate state is process-local and owner-thread-only. | Every field the loop tests lives in the interpreter `ProcessImpl` inside the leased task, or in the slot's `ProcessBifCtx`. Cross-thread events arrive as signals, epochs or staged arrivals and are polled at receive, call and yield points, not per instruction. | Yes | No |
| J9 | Slot yield requests are owner-thread one-shots, while required inbox-prefix service is a retained level. | `ResidentBodyContents` owns `ResidentSlotRequests`: GC and system-task bits clear at slot entry or when selected, while the separate prefix-service `Cell<bool>` is refreshed from `RequiredInboxPrefix::needs_service` and remains set until that owner acknowledges completion. `ResidentOps` reads the cell directly after each completed instruction; no callback-table action dispatch occurs. | Yes | No |

The storage qualification law needs no additional S1 custody change: the
exclusive scope already exists (J2). The resident request cell and typed term
lender in section 5.2 do depend on the exact body and scope remaining together
for the run lease; the callbacks borrow those authorities directly.

## 3. Proof sites

### 3.1 Removed from the common path

| Site | Today | Under S2 |
| --- | --- | --- |
| `LiveB5Source::open_region_set_detach` per read (`storage.rs:7371`), reached from `owner_read.rs:200`, `:258`, `:328`, `:1048`, `term_ref.rs:61`, `semantic_source.rs:127`, `:169` | header decode, descriptor read and validation, layout reconstruction per operand | Once per segment and once after each movement (J1, J2). The 96 production call sites keep working on their own `&self` owner; the ones on the scope's read path take the segment's source. |
| `validate_domain_liveness` in immediate classification and `class()` (`semantic_source.rs:133-135`, `term_ref.rs:888`) | `Weak::upgrade` per class test | Deleted. Segment open compares the marker's domain with the scheduler lease's domain once (J3). |
| `CanonicalSmall::new` and `atom_registry::resolve` in classification (`semantic_source.rs:138`, `:142`) | re-check of decoded immediates | `debug_assert!` (J4). |
| Eager `current_vm_wire_identity` in `LiveRegionSemanticSource::new` and `from_open_source` (`semantic_source.rs:173`, `:191`) | upgrade plus `Atom` clone per semantic source | Lazy: fetched on first identity-bearing use within one operation, then reused for that operation only (J7). |
| Second `direct_coordinate` in `class_in_open_source` (`term_ref.rs:918`) after `validate_decoded_owner_term_in_source` | two coordinate searches per class | One. The minted view carries its coordinate. |
| Payload `validate()` in `with_validated_external` (`storage.rs:8290-8340`) | per external read | `debug_assert!` (J5). Slot bounds, root offset, kind and record locator stay (3.2). |
| Exact-start test for children (`direct_coordinate` start lookup on words read out of a qualified object) | per child | `debug_assert!`. Release keeps the range test, which is the memory-safety bound (J6). |
| `with_owner_term_read_loan` lazy per-operation source (`term_ref.rs:146`, `:52-67`) | one opening per operation | The loan borrows the segment's source. The doc comment changes to "qualified when it enters the loan". |
| `is_tagged_tuple` through `semantic_source()` (`term_ref.rs:1662`) | semantic source plus wire identity per test | Direct header and first-field test under the segment. |
| `try_rooted_cons_build` root admission (`owner_term_build.rs:790-804`) and its source openings (`:805-810`, `storage.rs:11365`) | `root_scan_identity` plus two `admit` calls and up to three openings per cons | Deleted for register and immediate operands (J6). Writes go through the segment append (section 4.4). |
| `ResidentPutListRequest` on the fitting path (`interp dispatch/data.rs:417-467`, `resident/stateless_prepare.rs:525-565`) | request object, generation check, instruction re-read from the module, operand compare | Deleted for the fitting case. The request path stays for a capacity miss and for compound literal operands. |
| Per-instruction gates (`interp lib.rs:9836`, `:9842`, `:9862`, `:9897`, `:9906`, `:9924`, `:9931`, `:9934`, `:9936`, `:9953`, `:10043`, `:10056`, `:10060`, `:10024`, `:10069`) | about 15 tests and 2 stores per instruction | Behind one obligations word (section 5). |
| `finish_successful_instruction_postlude` -> `ResidentOps::take_instruction_action` | three crate layers and a callback-table lookup after each instruction | Direct read of the resident one-shot cell and separate signal-service level; action boundary unchanged. |
| `msacc::transition_home_phase` (`bif-erlang msacc.rs:296-317`) | VM-global `Mutex` plus SipHash entry per phase change, even with msacc off | Per-home atomic phase; the lock only while enabled or gathering (section 7). |

### 3.2 Kept

| Site | Why it stays |
| --- | --- |
| Segment open: `live_base_and_layout`, `read_canonical_descriptor`, `DirectLayout::reconstruct`, marker domain and generation | The one per-segment qualification. |
| Mint: `decode` plus `direct_coordinate` (`storage.rs:8212`) for every holder word that enters the segment (registers, Y slots, mailbox words, pins, BIF arguments) | ADR 0041's O(1) owner-local projection, and the check that catches a missing-root bug (J6). About 10-15 instructions. |
| Mint of external words: slot bound, root offset, `Boxed` kind, record locator and extent (`storage.rs:8274-8289`, `record_pointer` `:8112`) | O(1); the slot may have been reused since the word was written (ADR 0041 reuse law). |
| Range test on every dereference | Memory safety. A word that fails it is rejected, never followed. |
| Vacancy test on the two start bytes before an append (`storage.rs:11368-11377`) | Two byte loads; the young tail may hold imported fragment storage. |
| Activated module literal operands (`interp lexical.rs:2468`) and Fragment or literal-origin provenance (`storage.rs:7417` and the fragment import validators) | Foreign provenance, qualified per range by its own owner. |
| `RegionSetOwner::with_term_ref(lease, ..)` (`owner_read.rs:104`) | The lease-checked entry for callers that hold no scope. |
| Root inventory admission at moving operations (`RunningRootInventory::admit`, collection) | Movement still validates every root. S2 removes admission only from nonmoving writes. |
| Match-context cursor and binary window checks | They protect a mutable cursor, not geometry. |
| Wire identity per identity-bearing operation | J7. |
| Module switch, instruction fetch, static cost, reduction debit, step cap, yield test, `young_alloc_pressure` | The baseline prologue. |

## 4. Types

### 4.1 `RegionSetSegment` (dreamvm-term, `region_set/storage.rs`)

```rust
/// One process owner, opened once for one exclusive scope.
///
/// Reads borrow the segment. Mutation takes `owner_mut`, whose guard
/// re-qualifies the geometry when it drops. No path reaches the owner
/// mutably except through this guard while the segment exists.
#[doc(hidden)]
pub struct RegionSetSegment<'o> {
    owner: &'o mut RegionSetOwner,
    geometry: Option<SegmentGeometry>,
    reserved_young_words: usize,
    _thread_bound: PhantomData<Rc<()>>,
}

/// Private: descriptor copy, direct layout, allocation layout.
struct SegmentGeometry {
    allocation: Layout,
    descriptor: CanonicalDescriptor,
    direct: DirectLayout,
}

pub struct RegionSetSegmentMut<'s, 'o> { segment: &'s mut RegionSetSegment<'o> }
// DerefMut<Target = RegionSetOwner>; Drop re-opens geometry, never panics.
```

- **Open.** `RegionSetOwner::open_segment(&mut self, lease: &SchedulerTermLease)`
  checks marker domain pointer equals lease domain pointer (J3) and runs the
  existing detach-source qualification once. A closed or malformed owner
  yields a segment with `geometry: None`, whose reads return the same
  `OwnerStorageMalformed` rejection they return today.
- **Read.** `segment.read_loan(&self) -> RegionSetTermReadLoan<'_>` and
  `segment.term_ref(&self, word) -> Result<RegionSetTermRef<'_>, _>`. Both
  build a `LiveB5Source` from the geometry by copying it and re-deriving the
  base from `owner.handle`. That constructor is safe code in `storage.rs`; it
  reuses the existing `live_header` dereference. `debug_assert!`s re-read the
  descriptor and compare.
- **Mutate.** `segment.owner_mut(&mut self) -> RegionSetSegmentMut<'_, 'o>`.
  It clears `reserved_young_words`. Its `Drop` re-opens the geometry. A panic
  during the guard re-opens during unwind, and failure stores `None`.
- **Append.** `try_append_cons(&mut self, head, tail)` and
  `try_append_tuple(&mut self, elements)` (section 4.4) update the cached
  descriptor in place.

Why a word cannot be read outside a proven segment: an `ExecutionWord` is
inert and grants nothing (ADR 0041). Projection exists only on
`RegionSetTermRef<'s>` and `RegionSetMapValueRef<'s>`, which are constructible
only from `&'s RegionSetSegment` or the lease-checked entry. They borrow the
segment, so the borrow checker ends every view before `owner_mut` or an
append can run. The geometry is never stale, because the only route to
`&mut RegionSetOwner` is the guard that re-qualifies it.

### 4.2 `ProcessTermScope` holds the segment (dreamvm-gc)

`ProcessHeap` groups its non-owner fields (limits, binary-vheap policy, GC
counters) into one private `ProcessHeapPolicy` with no size change.
`with_term_scope` splits the borrow:

```rust
pub struct ProcessTermScope<'scope> {
    region: RegionSetSegment<'scope>,
    policy: &'scope mut ProcessHeapPolicy,
    _thread_bound: PhantomData<Rc<()>>,
}
```

It needs the scheduler lease to open the segment, so `with_term_scope` gains
a `&SchedulerTermLease` argument. The lease is the scheduler's own
(`ProcessState::term_domain_lease`, `table.rs:9703`); commit 2 threads it into
the store projections that call `with_term_scope` and into the prepublication
admission scopes that build BEAM, fiber and native-host tasks before
publication (`ProcessTable::with_initial_term_scope`, `table.rs:13715`, and
`with_selected_fiber_bootstrap_term_scope`, `:13729`). The 339 non-test uses of
`self.heap.region_set` in gc become `self.region.owner()` (shared) or
`self.region.owner_mut()` (exclusive). The compiler finds every one. There is
no convention to forget.

`ProcessTermContext` now stores a typed reborrow of the exact `ProcessTermScope`
in `Cell<Option<ProcessTermScope>>`. The reborrow shares the parent's segment
and policy and cannot outlive its mutable borrow. A private guard takes the
scope for one operation and restores it in `Drop`, including during unwinding.
This removes the single-implementor `CurrentProcessHeapBackend` trait and its
vtable without erasing the scope lifetime or weakening the higher-ranked view
boundary.

### 4.3 Views

`RegionSetTermRef` keeps its public methods. Its `source` field becomes
non-optional and points at the segment's source, and it carries the minted
coordinate (`DirectSpace`, start index, kind) so `class`, `tuple_arity`,
`with_tuple_element`, `with_cons` and `is_tagged_tuple` do not search again.
`LiveRegionSemanticSource` gains a lazily filled wire identity
(`OnceCell<(Atom, u32)>` per operation). The 33 files outside dreamvm-term that use
`RegionSetTermRef` do not change.

### 4.4 Construction, `test_heap` style

```text
test_heap(Need, Live):
    if young_capacity - young_len >= Need: reserved_young_words = Need   (no movement)
    else: today's path (request_young_capacity / yield / slot-boundary GC)
put_list(H, T, D) and put_tuple2(D, Elements):
    operands: registers and immediates as words; a compound literal or an
              image operand takes the existing request path, before any write
    capacity: reserved >= n ? reserved -= n : (young_len + n <= capacity and both starts vacant)
              miss -> existing request path, no write
    write:    words, start bytes, then one young_len store (publish)
```

- No root admission: register words are valid holders (J6). A `NonValue`
  operand is a one-compare release check, as today.
- Publish happens once per instruction, so every instruction boundary is a
  consistent heap. A reservation is a capacity fact, not claimed storage. A
  GC, exception or yield after `test_heap` therefore needs no flush or
  rollback; `owner_mut` and segment close discard the reservation.
- Maps, binaries, floats, bignums and funs keep their current builders. The
  2-key map row (135K vs 3.1K) is the generic map settlement holder, which is
  S3 and S5 work.

### 4.5 Literals: S5, not S2

An OTP-style literal area (words point into a qualified immutable range that
GC skips and heap accounting excludes) needs four things S2 does not have:

- a new cold descriptor kind holding the activated literal Fragment;
- collection that traces the slot but never copies the range;
- a purge protocol that copies referenced literals into every process before
  the area is released (OTP's literal area collector,
  `erts/emulator/beam/beam_bif_load.c:1465-1540`);
- an ADR 0049 change from the literal-origin vector to a skip range.

That is collector, purge and lifecycle work, and it belongs with S5's
preserving minor GC. S2 supplies the access law it needs: foreign-provenance
words are qualified per range at segment open, not per use. On the basket the
literal cost is under 0.1%.

**Flagged divergence.** Tip counts copied literals in `total_heap_size`
(233 to 514,837 words for a 20,000-entry literal, data.md S8a). OTP keeps
literals outside the process heap (`erts_is_literal` tests throughout
`erts/emulator/beam/erl_gc.c`). `process_info(_, heap_size | total_heap_size)`
therefore differs from OTP for any process holding a large literal. It is
BEAM-observable and should be recorded in the parity register now. S5 fixes it.

## 5. The obligations word (dreamvm-interp, then runtime)

### 5.1 Interpreter gates

`ProcessImpl` gains one private `DispatchGates` holding a `bits: u32` and,
moved out of `ProcessImpl`, every field the loop tests per instruction:

| Bit | Field(s) | Today (`lib.rs`) |
| --- | --- | --- |
| `RETIREMENT` | `resident_code_mutation_retirement` | `:9836` |
| `NATIVE_RETURN_TRACE` | `selected_call_trace` with a native origin, or a frame `return_trace` with one | `:9842`, `:12293` |
| `COMPLETED_CALL_TRACE` | `selected_completed_call_trace_entry` | `:9862` |
| `ADMITTED_ENTRY` | `admitted_beam_call_entry` | `:9897` |
| `PAID_CALL_SOURCE` | `paid_call_source` | `:9906`, `:10046` |
| `SEMANTIC_BARRIER` | lexical semantic workspace barrier | `:9924` |
| `TRACE_PATTERN_PAID` | trace-pattern paid cost | `:9931` |
| `NATIVE_STATE` | native call state and paid native instruction | `:9934`, `:10060` |
| `STATELESS_HOLDER` | `resident_stateless_bif` | `:9936`, `:9953` |
| `SAVED_CALL_REFRESH` | `saved_call_refresh_pending` | `:10056` |
| `DEBUGGER` | `debugger_x_context`, frame `debugger_saved_x` | `:10024`, `:10069`, `:9158` |

Setters that make a field `Some` set its bit. Nothing else can, because the
fields are private to `DispatchGates`. The slow path is today's code verbatim
followed by `gates.recompute()`, which clears every bit whose field is `None`.
An over-set bit costs one slow iteration. An under-set bit is impossible
without editing `DispatchGates`, and a `debug_assert!` checks `bits == 0`
implies all fields `None` at the top of every iteration in debug builds.

```text
loop:
    if gates.bits != 0 { slow_prologue(); }   // today's checks
    module switch; fetch; cost = static; fcalls -= cost; steps += 1
    yield test (unchanged); external-call admission (only for call opcodes)
    dispatch_instr
    successful postlude: slot_requests.take_instruction_action(preemptible)
```

### 5.2 Scheduler request flags

`ResidentBodyContents` owns one `ResidentSlotRequests`. Its `Cell<u8>` holds
the GC and system-task one-shots; a separate `Cell<bool>` holds whether the
retained `RequiredInboxPrefix` still needs service.
`ActiveBeamResidentScope` and the fitting-send binding borrow the same cell.
`ResidentOps` reads and updates it directly, so the completed-instruction
action check no longer crosses the mutable callback table, scheduler callback
and lease accessor.
Production `take_self_*` lease accessors and callback entries are removed;
test-only lease helpers remain for ownership tests.

Slot entry clears only the GC/system one-shots, then refreshes the separate
prefix-service level from the resident owner. Exact fetch and Service
acknowledgment paths update that level. Required prefix work remains pending
across dispatcher reentry, and one-shot cleanup cannot clear it. GC still
precedes system-task yield, which precedes signal drain, at the
same successful-instruction postlude as before. The original IP, reduction
debit, and signal-fetch boundary do not move.

## 6. ADR effect

[ADR 0060](../decisions/0060-slot-scoped-storage-access.md) records:

- the segment and mint law (the ADR 0041 conformance statement);
- one amendment to ADR 0041's `execution-word-v1` sentence "Projection
  validates an exact object start in a live process block": exact-start
  validation is required when a holder word enters a segment; children
  projected from a qualified object are range-checked, with exact start as a
  debug assertion;
- that ADR 0049's audited module hosts the segment with no new unsafe block,
  and that its Miri, property and fault obligations extend to it;
- that the literal area is deferred to S5, and the flagged heap-size
  divergence.

No new unsafe. The segment's source constructor copies integers and reuses
the existing `live_header` dereference. Appends reuse the existing audited
writer at `storage.rs:11398-11426`. ADR 0013's tagged-word kernel is untouched.

## 7. Scheduler-local accounting

- **msacc.** Each home gets one registered `MsaccHome { phase: AtomicU8,
  counters: Mutex<MsaccCounters> }`. A transition stores the phase (Relaxed)
  and returns when neither msacc nor wall-time accounting is enabled.
  Enabled transitions lock only their own home. `settle_live_home_prefixes`
  and enable or disable lock every home in id order, so the reader's snapshot
  stays serialized against transitions. The VM-global `msacc_counters` map is
  deleted.
- **Clock.** `VmClock::observe` once per slot entry, reused only by
  microstate and scheduler accounting. Timer deadlines (`erlang:start_timer`,
  `send_after`, `receive ... after`), `erlang:monotonic_time/0,1`,
  `erlang:system_time/0,1` and every other time BIF keep their own reads. Under
  the virtual clock a process can call `dreamvm_test:advance/1` and then start
  a timer in the same slot; a deadline taken from the slot's cached
  observation would precede virtual now and fire at once. The measured
  per-slot observes come from accounting, so this keeps the whole gain. A
  virtual-clock test advances and then starts a timer and a `receive ...
  after` in one slot, and compares with the same sequence split across two
  slots.
- **Trace retirements.** `drain_selected_trace_session_retirements_on`
  (called from `run_loop/mod.rs:5445`) reads a `retirements_pending: AtomicU64`
  generation before taking `VmRegistries`.
- **Cold product entry.** `observe_cold_product_entry`
  (`dreamvm-jit-cranelift/src/native_code_service.rs:2634`) gets a saturated bit in the interpreter
  call-site cache, so a saturated site takes no mutex.

These are tunables (deep-dive M9). They join S2 because the obligations word
removes the per-instruction tax and leaves these as the next per-slot tax. No
ADR.

## 8. Failure modes

| Event | Under S2 |
| --- | --- |
| GC or growth mid-slot | Only through `owner_mut` (J1, J2). The borrow checker has already ended every view. The guard re-opens on drop, and the next read uses fresh geometry. The reservation is cleared. |
| Moving install, import, or self-send into the own heap | Same path as above. Same-owner delivery receives the same scope (`run_loop/mod.rs:7495-7500`), so it cannot open a second segment. |
| Budget yield, trap, park, native handoff | The dispatcher run ends, then the context, the scope and the segment. The next slot opens a new segment, costing one opening per slot. |
| Trace from another thread | Arrives as an epoch or signal. It never touches the heap off-thread. Message trace builds on the owner thread under the same scope type (`selected_message_trace_primitive.rs:179`). |
| `process_info` from another thread | An introspection signal answered by the owner under its lease (S1 section 4). A reply build is a mutation through the scope. |
| Native frame | Generated code reads through `ProcessTermScope::with_term_read_loan` (`selected_native_entry.rs:2820`), so it reads the segment. Its loan "excludes movement and graph-edge mutation" (`selected_native_entry.rs:3522`), which is now enforced by the borrow. Statepoint roots are published at suspension, after the segment has ended. |
| Exception mid-construction | Operands and capacity are decided before the first write, and the writes cannot fail. An exception between instructions finds a published heap and an unclaimed reservation. |
| Panic inside a read or a guard | The guard's `Drop` re-opens and never panics. The lease drop restores the body as `RecoveryPending` (S1). |
| Stale holder word (a missing-root bug) | Caught at mint by the exact-start test, as today. A stale child cannot exist unless relocation skipped an interior, which ADR 0049's validation forbids. It would still fail the range test, not read out of bounds. |
| Node rename mid-slot (`net_kernel:start`) | Wire identity is fetched per identity-bearing operation (J7), so the next pid compare or `term_to_binary` sees the new name. |
| VM halt or term-domain close | The scheduler's lease keeps the domain state alive until the scheduler ends (J3). Closing and publication phases are still checked by publication paths, which S2 does not touch. |
| Obligation bit missed | Impossible outside `DispatchGates`. A debug assertion checks it per iteration, and a test-only all-slow run is the differential (section 9). |

## 9. Test plan

Each item says what a missed qualification would look like.

1. **Counters (commit 1, test-observability).** Per-thread counts of B5 source
   openings, `Weak::upgrade` from read paths, wire-identity reads, root
   admissions from nonmoving builds, and dispatch slow-prologue entries. Laws
   in `crates/dreamvm-sched/tests/slot_storage_opens.rs` on real `.beam`
   fixtures (ring hop, gen_server call, `selp` past 100 junk messages, the
   `ddp` cons loop): first at today's bounds, then tightened per commit to
   openings at most 1 + movements per slot segment, 0 upgrades, 0 admissions
   per `put_list`, and 0 slow prologues per instruction on the cons loop.
2. **Property: segment equals fresh open.** A `proptest` model over one
   `ProcessHeap` interleaves random segment reads of every family (class,
   arity, element, cons, tagged tuple, exact probe, small), segment appends
   with and without reservations, and `owner_mut` operations (growth, minor
   and major collection, moving install, cold-slot install and reuse). After
   every step, a test-only oracle that opens a fresh source per read must agree
   with the segment on every live root. This oracle is test scaffolding, not a
   selector.
3. **Property: construction.** Random `put_list`/`put_tuple2` programs with
   random `test_heap` needs and forced capacity misses. The heap built by the
   segment path and the heap built by today's rooted path must be structurally
   equal, with the same word counts. `young_range_is_vacant` must hold past
   `young_len` after every instruction.
   Ordinary collection prepares physical young headroom from the same marked
   facts that select its next semantic capacity. The floor covers the actual
   destination plus semantic free words, including retained literal direct
   words and excluding mailbox-only or cold-object policy charges. It is
   selected after original max-heap admission and before publication. Deferred
   max-heap service retains the original request and policy observation, then
   selects geometry on allowed resume. Hibernate still shrinks exactly. The real call round-trip construction
   ceiling remains zero, including its server's small reply tuple.
4. **Obligations differential (test configuration).** A `cfg(test)` switch
   forces `bits = !0`, so every iteration takes the slow path. The interp
   corpus and the trace, debugger, save_calls, purge-retirement, hibernate,
   self-GC and signal-drain fixtures run both ways. Output, reductions,
   `context_switches`, trace messages and yield IPs must be identical. The
   switch exists in test builds only.
5. **Miri.** The existing B5 Miri suite gains segment open, read, append,
   guard re-open after growth and relocation, and a fabricated stale direct
   word rejected after relocation. Miri must report no UB on any path.
6. **Fault.** Injected allocation failure during growth under a guard, and a
   panic in a read callback and inside a guard. Assert: the owner is
   unchanged or terminal exactly as today, the segment re-opens or reads as
   `OwnerStorageMalformed`, and no view survives.
7. **Differential (ADR 0008, pinned OTP 29.0.5).** The existing corpus plus
   ring and gen_server output; selective receive past junk;
   `is_tagged_tuple`, `element/2`, `=:=` on tuples, lists, bignums, floats,
   refs, pids and funs; `erts_debug:same/2` literal aliasing (the
   `map_ops_test` fixture); a node rename mid-process followed by
   `term_to_binary(self())` and pid compares in the same slot; trace and
   return_trace on a busy loop; exceptions between `test_heap` and the last
   `put`; `process_info` heap sizes after GC on a process with no large
   literal (unchanged); and the `ddp` probes. Compare stdout and message
   order.
8. **Layers.** `cargo xtask check-layers` after each commit. The segment adds
   no edge: gc already depends on term and gains only a lease argument.

## 10. Commit plan and file fence

Ordered and compilable. Each commit runs its crates' tests plus
`check-layers`. Commits 2, 4, 6 and 8 also run workspace nextest. The S1+S2
series ends with one `just preflight`.

1. **test(runtime): count storage openings and dispatch slow paths.** Counters
   and laws at current bounds (9.1). Files: term
   `collection_allocation_observation.rs` (or a sibling observation module),
   gc observation, `crates/dreamvm-sched/tests/slot_storage_opens.rs`, interp
   test-observability counter. Parallel with S1 1-5.
2. **perf(dreamvm-term, dreamvm-gc): read each scope through one storage
   segment.** `RegionSetSegment`, `ProcessHeapPolicy` split, `ProcessTermScope`
   holds the segment, `with_term_scope` takes the lease, gc's `region_set`
   uses become `owner()`/`owner_mut()`, the read loan and `with_owner_term_ref`
   family take the segment source. Property 9.2 and Miri 9.5 land here. Law:
   openings per slot segment at most 1 + movements. Files: term
   `region_set/storage.rs` (segment section), `storage/term_ref.rs`,
   `storage/owner_read.rs`; gc `heap.rs`, `heap/scope_*.rs`, `heap/collection.rs`,
   `heap/owner_transfer.rs`, `heap/sizing.rs`; the `with_term_scope` callers
   (sched `resident_store.rs:1305`, `:2050-2418`, `:9717`,
   `root_inventory.rs`, `process_kernel/active_scope/port.rs`; process
   `table.rs:13715` and `:13729`; and tests). The
   sched lines are the projection helpers, outside S1's lease, peer,
   acquisition, close and migration sections; S1 is notified of the signature
   change. Parallel with S1 1-5, after confirming no S1 commit edits those
   helpers.
3. **perf(dreamvm-term): classify and project without per-word domain work.**
   Section 3.1 rows 2 to 9: no liveness upgrade, debug-only immediate and
   payload re-checks, lazy wire identity, single coordinate, direct
   `is_tagged_tuple`, child exact start as a debug assertion. Files: term
   `storage/semantic_source.rs`, `storage/term_ref.rs`, `storage/owner_read.rs`,
   `storage.rs` (`with_validated_external` only). Law: 0 upgrades and 0 wire
   reads per class test. Parallel with S1.
4. **perf(runtime): build cons and tuple cells test_heap-style.**
   `try_append_cons`/`try_append_tuple` and the reservation;
   `ProcessTermScope::try_put_list`/`try_put_tuple`; interp `op_test_heap_local`,
   `op_put_list`, `op_put_tuple` fast path; `try_rooted_cons_build`'s
   admission and the fitting `ResidentPutListRequest` branch deleted.
   Property 9.3. Files: term `storage/owner_term_build.rs`, `storage.rs`
   (append writer); gc `heap/scope_build.rs`; interp `dispatch/data.rs`,
   `resident/stateless_prepare.rs`. Parallel with S1.
5. **perf(dreamvm-interp): test per-instruction obligations once.**
   `DispatchGates`, setters at every assignment site, the fast loop, and the
   test-only all-slow switch with differential 9.4. Files: interp `lib.rs`
   (`ProcessImpl` fields, `run_slot` `:9835-10120`, setter sites) and other
   interp files that assign the moved fields. It does not touch S1's six call
   sites (`lib.rs:17779`, `:20228`, `:20269`, `:20302`, `:20424`, `:22085`).
   Parallel with S1, with a rebase if line drift collides.
6. **perf(runtime): read the slot's self-requests inline.** Delivered as
   described in section 5.2. The cell follows the resident body and is shared
   by interpreter, native entry and fitting-send consumers. The postlude keeps
   the same instruction boundary.
7. **perf(dreamvm-bif-erlang, dreamvm-sched): keep phase accounting
   scheduler-local.** Section 7. Files: bif-erlang `msacc.rs`,
   `vm_registries.rs` (msacc fields); sched `run_loop/mod.rs` (slot prologue
   and epilogue accounting and the trace-retirement check, not S1's call site
   at `:6286`), jit-cranelift `native_code_service.rs` (cold-entry observation); interp
   call-site cache bit. Parallel with S1. It needs S4's agreement if S4 is
   editing `native_code_service.rs`.
8. **perf(dreamvm-process): lend scope terms without a dynamic backend.**
   Delivered with a typed, panic-safe `Cell<Option<ProcessTermScope>>` holding
   a same-segment reborrow and HRTB consumer boundaries. The
   single-implementor trait and its backend module are deleted. No additional
   performance claim is made here.
9. **docs: accept ADR 0060.** ADR status, ADR 0041 and 0049 status lines, the
   decisions README, `docs/crates/dreamvm-term.md`, `dreamvm-gc.md` and
   `dreamvm-interp.md` (segment, mint law, construction, obligations), the
   parity register row for literal heap sizes, and a perf run record with the
   measured rows below.

**Fence against S3.** S3 owns the send and effect path: sched
`process_kernel/active_scope/*`, term `storage/direct_copy.rs`,
`dreamvm-alloc`. S2 does not edit them. S3 consumes `ProcessTermScope` through
`with_fitting_send_source`. That signature is unchanged, but gc
`heap/scope_*.rs` bodies change in commit 2. S3 commits that edit gc scope
files land after S2 commit 2 and use `owner_mut()`. S2 and S3 meet only at
that API.

**Fence against S1.** Commits 1 to 5 and 7 run beside S1 1 to 5. Commits 6
and 8 follow S1 commit 7. The shared files are the `with_term_scope` call
sites in `resident_store.rs` (commit 2, projection helpers only) and
`run_loop/mod.rs` (commit 7, accounting lines only).

## 11. Expected gain

Built from the leaf table in the architecture deep-dive (section 2.1: M2,
M12, M9 per-op deltas, tip minus base). Removal fractions: M2 80% on every
row except ETF; M12 70%; M9 95%. ETF's M2 is multiplied by the rooted
relation engine, which re-enters per child and per slice. S2 removes the
per-child openings inside a slice but not the engine, so ETF is taken at 40%
(range 30-50%); the rest is S5. Leaf categories do not overlap, so S1 and S2
add.

| Row | base/op | tip/op | M2 / M12 / M9 delta | removed by S2 | tip after S2 | ratio now | after S2 | after S1+S2 |
| --- | ---: | ---: | --- | ---: | ---: | ---: | ---: | ---: |
| Ring hop | 15.1k | 62.9k | 7.5k / 9.1k / 3.8k | 16.0k | 46.9k | 4.18 | 3.11 | 2.28 |
| Gen_server call | 144.6k | 676.3k | 98.8k / 98.4k / 18.3k | 165.3k | 511.0k | 4.68 | 3.53 | 2.57 |
| Selective receive, per skipped message | 1,362 | 5,464 | 1,629 / 1,459 / -2 | 2,324 | 3,140 | 4.01 | 2.31 | 1.42 |
| Parser, per pass | 239.8M | 880.6M | 144.3M / 0.9M / 4.1M | 119.9M | 760.7M | 3.67 | 3.17 | 3.15 |
| ETF, per iteration | 26.0M | 398.6M | 160.0M / 1.6M / 0.8M | 65.9M | 332.7M | 15.3 | 12.8 | 12.6 |
| External calls, per call | 173 | 1,108 | 85 / 3 / 4 | 74 | 1,034 | 6.41 | 5.98 | 5.92 |
| Identity append, per call | 100 | 2,964 | 63 / 2 / 1 | 53 | 2,911 | 29.6 | 29.1 | 29.1 |
| Counters, per add | 1,087 | 3,936 | 86 / 2 / 3 | 73 | 3,863 | 3.62 | 3.55 | 3.55 |
| Fib 37, per call | 45.3 | 73.7 | 2 / 0 / 2 | 3.5 | 70.2 | 1.63 | 1.55 | 1.51 |
| Boot | 90.2M | 656.6M | 37.7M / 17.7M / 17.3M | 59.0M | 597.6M | 7.28 | 6.63 | 6.15 |

The S1+S2 column subtracts S1's own removal estimates (S1 design, section 8).

The construction probe (`ddp` cons loop, 760 base vs 11,946 tip per element)
should fall to about 8k: `put_list` from 1,505 to under 200, instruction-action
polling from 300 to under 10, trace gating from 235 to under 10, and the
`N == 0` test from 1,100 to under 100. GC (2.3k), the `length/1`
continuation (1k) and call entry remain. The map and literal-operand probes
do not move; they are S3 and S5.

The removal fractions are engineering estimates on measured deltas, not
measurements. Commit 9 replaces them with interleaved `perf stat`
instructions:u rows on the same fixtures and binaries procedure as the
attribution run. Where a row misses its target, the counters from commit 1
say which layer kept the cost.

What S2 does not reach: the native host loop and per-call entry facts (M8,
M8a: cxa, app and cnt stay S4 rows), the rooted relation and codec engines
(M10: ETF stays an S5 row), and effect settlement (M3/M4: gen_server's 40%
settlement bucket is S3).

## Not pursued

- **A cheaper per-read open** (cache the layout behind an owner revision
  counter). It would need a revision word in the B5 header or `ProcessHeap`,
  which changes ADR 0049's 56-byte header or the density rows, and it would
  still compare per read. The borrow does the same job for free.
- **Unchecked child decode in release.** The range test is the memory-safety
  bound, and it costs a compare and a branch. Dropping it would need new
  unsafe reasoning for no measured need.
- **Claiming reserved storage at `test_heap`** (OTP's `HTOP` bump). It would
  create unpublished storage that every exit path must flush. Publishing per
  instruction costs one store and has no rollback edge.
- **A scheduler-local wire-identity cache.** The identity is mutable VM state
  (J7). Fetching it per identity operation is cheap enough once it stops
  happening per class test.
