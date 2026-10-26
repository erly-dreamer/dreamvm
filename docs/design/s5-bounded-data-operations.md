# S5: bounded data operations, the OTP way

Status: design for [ADR 0063](../decisions/0063-bounded-data-operations.md)
(Proposed). Date: 2026-10-19. Owned by the
[performance recovery plan](../plans/otp-performance-gap-closure.md). Builds on
the [S2](s2-slot-scoped-storage-access.md) storage contract
([ADR 0060](../decisions/0060-slot-scoped-storage-access.md)), the
[S3](s3-effects-commit-in-place.md) effect workspace and quiet-receiver law
([ADR 0061](../decisions/0061-commit-bounded-effects-in-place.md)) and the
[S4](s4-native-frames-and-links.md) native stack segment and helper table
([ADR 0062](../decisions/0062-native-stack-links-and-helpers.md)).

The draft's starting point is historical. Synchronous relations, fenced ETF
encoding, safe independent RegionSet buffers, the physical Old-preserving
Minor path, module literal areas and their same-VM carrier and release paths,
and selected iterator improvements are integrated; they are not new
implementation stages. Eligible persistent-map bindings also have
binding-owned literal areas, and point imports admit them. A `Fun` or
`NativeRecord` anywhere in a persistent binding keeps that complete binding on
the copied path. Complete persistent-value lifecycle and accounting, full
semantic-stock family coverage, removal of legacy literal-origin metadata, and
a later young-only Minor remain unfinished. The raw coallocated kernel is
retired. Read the current [Term scope](../crates/dreamvm-term.md) and
[recovery plan](../plans/otp-performance-gap-closure.md) before using dated
profiles or physical sketches below. Proposed formats still need reconciliation
with current consumers; this document does not select a new representation.

## Outcome

These are target contracts. The current boundary and remaining work are
separated in the opening status and section 9.

Relations, codecs, short scans, collection and literals cost what OTP's do,
with OTP's observable results:

1. **Relations do not yield.** `=:=`, `==`, `/=`, `=/=`, term order, `min`,
   `max`, `erlang:compare/2` style total order and map-key lookup decide in one
   pass over raw words under the slot's S2 segment, with an explicit stack in
   the per-scheduler workspace, no work bound, no root admission, no seen-set
   and no reductions beyond the instruction or BIF call itself. This is OTP's
   `eq()` and `erts_cmp_compound()` (`erts/emulator/beam/utils.c:1125`,
   `:1658`).
2. **Codec continuations hold raw words under a movement fence.** Every
   yielding BIF that OTP runs with `erts_set_gc_state(p, 0)` runs fenced:
   nothing moves the owner's heap until it completes, so its frames hold inert
   execution words and integer cursors instead of root-slab IDs.
3. **Short scans finish inline.** `length/1`, `lists:member/2`,
   `lists:reverse/2`, the `lists:key*` family, `++`, `--`, `binary:split`,
   `binary:match(es)` and the iolist family complete in the calling instruction
   when the input fits the process's remaining reductions times OTP's rate, and
   trap only past it.
4. **A minor collection preserves old storage.** One safe owner keeps
   independent young, old and cold storage. Minor promotes mature survivors
   into the existing old tail and replaces only young storage. It reads no old
   object words or cold children. Reached coordinates retain bounded start,
   kind and any explicit lease-generation checks. Heap sizes, GC counts and
   GC reductions follow one model of OTP's `erl_gc.c` arithmetic.
5. **Module literals live in literal areas.** A literal is a word into an
   immutable, shared source named by a per-process slot cohort.
   Collection keeps the cohort and never enters area payloads; heap accounting
   excludes it; local messages and spawn arguments share it; purge copies
   referenced literals into their holders before the area is released.

Historical targets from the 2026-10-18 attribution, instructions:u per op
unless noted. The measured tip values are historical and do not describe the
current product:

| Row or probe | Historical | Historical tip | S5 target |
| --- | ---: | ---: | ---: |
| ETF iteration | 26.0M | 398.6M | 25M to 40M; law-gated, see section 10 |
| ETF reductions, 500 iterations | 5.55M | 618.8M | OTP's 4.02M exactly |
| `=:=` on a 2,000-element list, per element | 130 to 135 | 27.7k to 28.5k | under 270 |
| `term_to_binary`, list of smalls, per element | 263 to 287 | 2,783 to 2,849 | under 400 |
| `binary:split` part build, per part | about 1k | about 17k | under 150 |
| forced GC holding a 20,000-entry module literal | 12K | 128M | under 20K |
| `total_heap_size`, process holding that literal | 233 | 514,837 | 233 (OTP) |
| minor collection | 84 to 125 per live word, O(old) enumeration | 650 to 1,100 per live word | under 100 per live young word, zero old words visited |
| `length/1` of a short list (`ddp` cons probe) | inline | 1,015 per call | under 60 |

## 1. Historical baseline: bounded data work on 2026-10-18

### 1.1 Relations

Compound `erlang:'=:='/2` first tries `exact_equal_bounded`
(`crates/dreamvm-term/src/execution_word/region_set/storage/inline_exact.rs:91-116`),
a non-yielding kernel bounded by `INLINE_EXACT_WORK = 4096` visited values and
an `INLINE_EQUALITY_STACK` of 64 pending objects
(`crates/dreamvm-term/src/execution_word/persistent_map_store/semantic_kernel.rs:456`,
`:459`, `:552-629`). Past either bound the attempt is discarded and the BIF
returns `YieldingBifStart` (`crates/dreamvm-bif-erlang/src/cmp.rs:274-294`).
`ComparisonContinuation` (`cmp.rs:139-191`) then advances
`context.advance_semantic_pair` in slices of `COMPARISON_WORK_PER_SLICE = 64`
(`cmp.rs:25`), through the scheduler's `RunningYieldingSemanticPairAccess`
(`crates/dreamvm-sched/src/process_kernel/yielding.rs:121-210`, `:2060`) into
the map-update candidate engine
(`storage/owner_map_semantic.rs:2251`), which re-admits each distinct child as
a resident root and calls `start_or_resume_lexical_semantic_sources_inner`
(`storage/lexical_semantic.rs:2824`). That call revalidates VM, domain and
publication identity and inserts into SipHash seen-sets. Every other relation
BIF (`<`, `>`, `=<`, `>=`, `max`, `min`, total order) always yields
(`cmp.rs:350-412`), even on two small integers.

The interpreter's `is_eq_exact` and friends take the same route: an immediate
probe, the bounded inline kernel (`crates/dreamvm-interp/src/resident/lexical.rs:1405-1440`),
then the resumable lexical workspace, which charges its work units to `fcalls`
(`lexical.rs:2383-2386`) and exits the slot with `LexicalSemanticService`.

Measured (data deep-dive, section 2.4): 1,709 instructions per element on the
inline path at N=1,000 and 27.7k to 28.5k per element on the rooted engine at
N>=2,000, against 130 to 135 historically. 2.16 to 2.26 lexical-source calls
per list element at about 12.4k instructions each. The ETF row spends 273.3M of
its 400M per iteration in `=:=`, and the rooted engine charges about 57K
reductions for an 8,000-element compare where OTP charges none.

OTP 29.0.5: `bif.tab:299` maps `=:=` to `seq_2`, which calls `eq()`
(`erts/emulator/beam/erl_bif_op.c`). `seqeq_2` and `CMP_EQ` implement `==`.
The exact `eq()` is a loop over raw `Eterm`s with a `WSTACK` and an `is_same` pointer
short-circuit (`utils.c:1125-1531`). It never yields, allocates only its
stack, holds no seen-set and charges nothing.

### 1.2 Codecs and other yielding data BIFs

`term_to_binary` runs `SelectedEtfContinuation` (`crates/dreamvm-bif-erlang/src/term_to_binary.rs:114-130`)
in slices of 256 work units (`:57`). Its frames are a 136-byte enum
(`:217-293`) whose every term position is a `YieldingRootId` into the
process-owned `ResidentYieldingRootSlab`
(`crates/dreamvm-process/src/yielding_roots.rs:33-44`), and every value is
classified by re-entering the owner (`etf_term_class`, sched `yielding.rs:2236`).
memcpy of those frames is 19.8M instructions per encode; 264 resumes per
encode. Decode builds a `SelectedEtfTermBuildRecipe` off heap, then installs it
in bounded chunks through the yielding destination
(`sched yielding.rs:412-560`), admitting roots and collecting between chunks.

Between slices the run loop keeps resuming the continuation inside the slot
(`crates/dreamvm-sched/src/run_loop/mod.rs:7402-7449`), but a pending signal
parks it for the signal service (`:7390-7400`), and slot-boundary collection
and post-dispatch GC seats (`:6829-6880`) may collect a process whose
continuation is still live. The encode-only row runs 101 collections against
4 historically: they occur between encode slices.

OTP: `term_to_binary_1` disables GC before its first trap
(`erts/emulator/beam/external.c:1444-1456`) and re-enables it when done
(`:1419-1438`); `binary_to_term_int` does the same from its first trap
(`:2117-2122`) to completion (`:2062-2065`, `:2102-2105`), sizes the result
first (`B2TSize`, `:2023-2030`) and preallocates once
(`erts_factory_proc_prealloc_init`, `:2042`). Its trap state holds raw
`Eterm`s in a magic binary.

### 1.3 Collection

B5 already has a separate old section with its own header-described capacity
(`CanonicalDescriptor` `old_len`, `old_capacity`,
`crates/dreamvm-term/src/execution_word/region_set/storage.rs:1866-1878`), a
high-water mark (`young_survivor_words`, same struct), and per-slot cold ages
(`HeapObjectAge::{Fresh, Survivor, Old}`, `storage.rs:1802-1832`). Minor mode
does promote: survivors below the high-water mark go to old, fresh survivors
stay young (`B5CollectionPlan::prepare`, `storage/collection.rs:1135-1149`,
`:1300-1316`). What it does not do is preserve anything:

- every collection, minor included, builds a replacement allocation and
  copies every live word into it (`finish_stopped_collection_trace`,
  `collection.rs:584-740`, `begin_stopped_replacement` at `:639`);
- minor mode pushes every old object as an extra root
  (`collection.rs:452-466`) and marks implicit old cold reachability
  (`extend_implicit_old_cold_reachability`, `:865`), so its cost includes an
  O(old) enumeration and an O(old) copy;
- every live word is re-validated, its object extent re-parsed
  (`direct_object_end`, `:1469`) and the candidate re-traced after the copy
  (`:690-697`).

Forced-collection probes measure 650 to 1,100 instructions per live word
against 84 to 125 historically (data deep-dive, S6). Decode-only spends 65
percent of its gap in GC: 273 collections on both sides, 7.1 times the
instructions per collection.

The policy numbers are already separate from physical storage:
`process_info(heap_size)` is `young_limit` and `total_heap_size` is
`young_limit + old_limit` (`crates/dreamvm-process/src/process.rs:1518-1530`,
`crates/dreamvm-gc/src/heap.rs:1010-1027`). They do not follow OTP after a
minor collection: `size_limits_after_minor` only grows the young limit
(`crates/dreamvm-gc/src/heap/sizing.rs:478-494`), while OTP sizes the new young
heap from use and shrinks it when it is mostly empty (`erl_gc.c:1462-1524`).
`old_full` (`heap.rs:962-964`) is not OTP's minor-to-major test, which compares
the mature size with the free old space and the old binary heap
(`erl_gc.c:1455-1457`). A parallel set of max-heap limits
(`max_heap_limits`, `heap.rs:349`; `MaxHeapSizeLimits`, `heap/sizing.rs:256`) tracks OTP's geometry separately for
`max_heap_size`. The `gcm` probe reports `heap_size == total_heap_size` after
forced minors where OTP reports a 233-word young heap.

### 1.4 Literals

The first use of a module literal copies it into the process heap
(`RegionSetOwner::try_reuse_activated_module_literals`,
`storage/owner_import.rs:872-960`; gc `heap/scope_install.rs:143`). Physical
aliasing of repeated fetches is preserved by a weak origin vector in the B5
header (`B5Header::literal_origins`, `storage.rs:1940-1956`, ADR 0049
"Qualified literal identity metadata"). Holding a 20,000-entry literal grows
`total_heap_size` from 233 to 514,837 words, costs 1.0 to 1.5G instructions
once, and every full collection then traces it: 128M per forced GC against
12K historically. Each literal operand use pays the stateless-BIF install path,
about 12K instructions and 6 allocations (30.7K against 968 per element in the
literal-operand probe).

Purge needs no literal handling today because no process word names literal
storage: `erts_internal:wait_release_literal_area_switch/1` returns `ok`
(`crates/dreamvm-bif-erlang/src/erts_internal.rs:1787-1825`), DREAM runs no
`erts_literal_area_collector`, and `code:purge/1` is intercepted into the
per-process `check_process_code` orchestrator
(`crates/dreamvm-interp/src/lib.rs:14735-14770`).

OTP keeps literals outside every process heap (`erts_is_literal` tests
throughout `erl_gc.c`), shares them in local messages, `enif_send`, alias
messages and spawn arguments (`size_object_litopt` at
`erl_message.c:771`, `erl_nif.c:971`, `erl_proc_sig_queue.c:2171`,
`erl_process.c:12546`), copies them into ETS (`db_store_term`, `erl_db_util.c:3559-3600`) and
into its own area for `persistent_term`, and releases an area only after every
process has copied what it holds (`beam_bif_load.c:1465-1520`;
`erts_garbage_collect_literals`, `erl_gc.c:1104-1200`; `handle_cla`,
`erl_proc_sig_queue.c:8114-8300`).

### 1.5 Short scans

`length/1` always returns `YieldingBifStart`
(`crates/dreamvm-bif-erlang/src/stdlib.rs:244-273`) and sizes each slice from
the full 4,000-reduction budget because "a continuation cannot see `fcalls`"
(`:258-266`). `lists:member/2`, `lists:keyfind/3` and `lists:reverse/2` do the
same (`crates/dreamvm-bif-lists/src/search.rs:34-51`, `:171-187`,
`construction.rs:18-38`), as do `iolist_to_binary`, `iolist_size` and
`iolist_to_iovec` (`stdlib.rs:6710-6752`) and `binary:split`
(`binary_mod.rs:777-822`). `binary:split` builds each part through
`prepend_binary_part` and `install_term_plan` (sched `yielding.rs:2464`,
`:3277`), 64 parts per slice (`binary_mod.rs:672`), about 17K instructions per
part.

OTP walks inline within `ERTS_BIF_REDS_LEFT(p) * rate` and traps only past it:
`length/1` at 16 cells per reduction (`erl_bif_guard.c:270-313`),
`lists:member/2` at 16 (`erl_bif_lists.c:1108-1141`), the key family at
`10 * CONTEXT_REDS` (`:1304-1361`), `lists:reverse/2` at `CELLS_PER_RED`, and
the binary search family at its loop factor (`erl_bif_binary.c:1470-1535`).
`do_split_global_result` allocates every part in one `HAlloc`.

### 1.6 Corrections to the outline and the plan

- **Promotion exists.** The outline and the attribution say nothing is
  promoted. Minor mode promotes below-high-water survivors
  (`collection.rs:1135-1149`). The cost is replacement and O(old) work, and the
  observable divergence comes from the policy arithmetic (1.3), not from a
  missing promotion.
- **An old section is not stable old storage.** B5's old offset depends on
  young capacity, and its base can move on growth. Part D replaces this
  coupling because OTP can admit Minor while independently growing young.
- **Resident flat maps are not limited to 32 pairs.** The 66-entry maps of the
  [inline map query record](../perf/runs/inline-map-query-2026-10-18.md) are
  `ResidentFlatMap` descriptors, so a flat map and a HAMT map of the same size
  and contents can meet in one relation. OTP never sees that pair. Part A
  handles it explicitly.

## 2. Invariants

| # | Invariant | Evidence | Holds today? | Needs |
| --- | --- | --- | --- | --- |
| R1 | Everything a relation reads is immutable while it reads: process direct and cold objects, activated literal Fragments, persistent map stores, binary windows. | Process storage moves or mutates only through `&mut RegionSetOwner` (S2 J1). Literal state is immutable after activation (`ActivatedModuleLiteralState`, `crates/dreamvm-term/src/execution_word/term_domain/module_literal.rs:192-200`). HAMT stores and semantic forests are `Arc`-shared and persistent (`HamtDescriptor`, `storage.rs:982-1000`). A writable binary's published window stays fixed while later epochs append past it (`ResidentBinaryLeaseDescriptor`, `storage.rs:694-706`). | Yes | S2 segment for the borrow |
| R2 | A relation allocates nothing in the heap and runs inside one segment borrow. | The kernel is a function of `&RegionSetSegment` and `&mut RelationStack`; the borrow checker ends it before any `owner_mut` (S2 4.1). | By construction | Existing S2 segment |
| R3 | Map field order is canonical per representation. Production flat maps are canonical at build; HAMT iteration order is a function of the key set. | `FlatMapPhysicalOrder::RetainedLifecycleOrder` is test-only (`storage.rs:869-877`). The HAMT preserves OTP iteration and collision order (ADR 0049, "Every valid BEAM graph remains admissible"). | Yes | Property test 8.3 |
| R4 | Terms are acyclic. | Construction writes only words that already exist (S2 J6). `update_record` copies (`crates/dreamvm-interp/src/dispatch/records.rs:755-761`); no in-place tuple update exists. | Yes | Debug assertion, property test |
| R5 | OTP relations charge no reductions beyond the instruction or BIF call. | `CMP_EQ` and `eq()` touch no `FCALLS` (`erl_bif_op.c:118`, `utils.c:1125`). | No: compound paths charge engine work | Part A |
| F1 | Storage moves only through a named set of mover entry points. | Growth and collection replace the handle under `&mut self` (`collection.rs:222-294`); moving installs do likewise (S2 J1). Each is reached from a `ProcessTermScope` method in gc `heap/collection.rs`, `scope_install.rs` or `scope_build.rs`. | Yes | Part B adds one check per entry point |
| F2 | A trapped process mutates its own heap only through its continuation. | One lease per slot (S1 I1). Other writers are deliveries, drains, GC requests, purge scans and owner transfer, each of which runs through the owner's scope or signal service (S2 section 8). | Yes | Part B refusal rules |
| F3 | OTP never moves a GC-disabled heap. | GC delayed: `erl_gc.c:751`; on-heap delivery refused: `erl_message.c:638-650`; GC system tasks saved: `erl_process.c:10827-10835`; CPC and CLA deferred: `beam_bif_load.c:1018`, `:1136`; re-enabled before exit cleanup: `erl_process.c:14392`. | OTP fact | Part B mirrors it |
| G1 | No old object references a young object, outside enumerated mutation points. | Immutable construction (R4); mutation points in section 3.4.5. | To prove per point | Part D, property test 8.4 |
| G2 | `young_survivor_words` is OTP's `HIGH_WATER`. | Promotion boundary (`collection.rs:1150-1167`); post-collection value (`:1316-1319`); OTP `minor_collection` uses `high_water - mature` (`erl_gc.c:1371-1397`). | Yes | Nothing |
| G3 | Heap sizes, GC counts and GC reductions are policy arithmetic, independent of physical capacity. | `process_info` reads `young_limit`/`old_limit`, not B5 capacity (`process.rs:1518-1530`). | Yes, but not OTP's arithmetic | Part D geometry |
| G4 | Collection sees every root. | `gc_root_authorities` destructures `ProcessImpl`; stopped collection consumes the complete root inventory (ADR 0049). | Yes | Native frame roots use the S4 root-inventory interface |
| L1 | A literal area is immutable for its lifetime and owned by its activation or persistent binding. | `ActivatedModuleLiteralCohort` is `Arc`-backed and VM-qualified (`module_literal.rs:165-200`); persistent-map areas retain their binding source. | Yes | Nothing |
| L2 | Repeated fetches of one literal are physically identical, before and after collection. | ADR 0049 literal identity; `map_ops_test` uses pinned OTP's `erts_debug:same/2`. | Module areas preserve identity; eligible map bindings retain source identity | Part E qualifies persistent lifecycle and release |
| L3 | Every literal edge has an explicit owner whose publication is ordered with release: a process, same-VM carrier, or persistent-term binding. | Module area slots, carrier manifests and release epochs use the process owner; eligible persistent-map values have binding-owned source slots. | Partly: persistent replacement, erase, release and accounting remain to qualify | Part E |
| P1 | OTP inline prefixes are pure functions of the input and `ERTS_BIF_REDS_LEFT`. | Section 1.5 citations. | No: DREAM always yields | Part C |

## 3. Design

### 3.1 Part A: one non-yielding relation kernel

The implemented equality cut covers `=:=`, `=/=`, `==`, `/=`, `is_eq_exact`,
`is_ne_exact`, `is_eq`, and `is_ne`, including existing generated exact-guard
callers. Its private kernel uses call-local fallible remainder frames under
the existing source loan. Exact or equivalent mode travels with each pending
pair and remainder. Normal children and values inherit that mode; map keys
force exact mode through their whole graph, including nested map values.
Matched HAMT values restore the caller's mode after exact candidate matching.
Scalar equivalence uses the existing precise integer/float comparison.
The cut does not require the proposed native stack, scheduler scratch, or
fence work. Runtime map queries retain their existing consumers.

HAMT and Hybrid equality borrows physical entries and probes overlay then
base using stored hashes. Different Hybrid partitions can compare equal.
Mixed arrays and HAMTs hash each array key once through the existing semantic
hash law. Canonical Fragment schedules remain qualified by each actual
borrowed root and enclosing publication plan; raw Fragment field order is
never inferred. Collision comparisons and retry use explicit frames.

The order consumer cut covers the four ordering operators, `min`, `max`,
`erts_internal:cmp_term`, and interpreter `is_lt`/`is_ge`, including external
and applied calls. It reuses the borrowed equality sources with a separate
private iterative loop. Exact key order and arithmetic value order travel
with pending pairs. All keys compare before any values, and a compound map
key remains exact throughout its graph. Canonical indexed pairs use their
existing semantic field schedules. Unordered Store and Hybrid maps gather
borrowed coordinates once and merge-sort with comparisons on that same
stack, including nested map keys. Wide resident Flat maps borrow physical
child words under the same source loan and normalize only the atom run once;
other key families retain their canonical order. This avoids repeated
canonical-field projection and keeps local scratch fallible. It adds no
persistent sorted-map owner.

OTP 29.0.5 `erl_utils.h` defines arithmetic and exact `erts_cmp` modes;
`utils.c` restores the caller's mode after map keys. Native-record
`field_order` restores definition order, as documented by `erl_record.h`;
the existing borrowed record projection already supplies it.
`erl_bif_guard.c::min_2` and `max_2` retain the first argument on numeric
ties. The documented `cmp_term` atom-index FlatMap exception remains
qualified in the BIF scope and upstream footguns. The operator continuation
is deleted; unrelated map, hash, and list-operation continuations remain.
Focused tests cover source forms, numeric precision, deep stack spill,
scratch refusal, every dispatch site, and zero traversal reductions.
Performance measurement remains a separate acceptance step.

The wider relation design below remains proposed. `select_val` is not a
compound-equality consumer: OTP validation restricts its choices to integers,
floats, and atoms.

#### 3.1.1 Scope

One kernel, `RelationKernel`, decides every BEAM relation on resident words:

| Relation | OTP | Callers |
| --- | --- | --- |
| exact equality | `eq()` | `=:=`, `=/=`, `is_eq_exact`, `is_ne_exact`, `lists:member/2`, key BIFs with exact keys, match specs, map key equality |
| equivalent equality | `erts_cmp(.., 0, 1)` | `==`, `/=`, `is_eq`, `is_ne`, `lists:keyfind/3` (uses `==` on keys) |
| arithmetic order | `erts_cmp(.., 0, 0)` | `<`, `>`, `=<`, `>=`, `max/2`, `min/2`, `is_lt`, `is_ge`, `lists:sort` paths in BIFs |
| total order | `erts_cmp(.., 1, 0)` | map key order in `maps:from_list`, `maps:keys` sorting, term printer ordering |
| internal key hash | `make_internal_hash` | map lookup, `get_map_elements`, `has_map_fields`, `maps:get/is_key/find` |

It is a function, not a continuation:

```rust
// dreamvm-term, region_set/storage/relation.rs (#![forbid(unsafe_code)])
pub(crate) fn relate(
    segment: &RegionSetSegment<'_>,
    stack: &mut RelationStack,
    left: ExecutionWord,
    right: ExecutionWord,
    relation: Relation,
) -> Result<RelationAnswer, RelationRejection>;

pub(crate) fn key_hash(
    segment: &RegionSetSegment<'_>,
    stack: &mut RelationStack,
    key: ExecutionWord,
) -> Result<u32, RelationRejection>;
```

`RelationAnswer` is `Equal(bool)` or `Order(Ordering)`. `RelationRejection`
is `Malformed` (a storage rejection, today's `OwnerStorageMalformed`) or
`StackExhausted` (allocation failure while growing the stack).

#### 3.1.2 Sources and decode

The kernel walks `ExecutionWord`s only. One private `classify(word)` under the
segment returns a node:

```text
Small | Atom | Nil                       immediate, compared by bits
Cons { head, tail }                      direct cons, or literal-area cons
Tuple { arity, fields }                  direct tuple, or literal-area tuple
Binary { window }                        byte and bit window, any backing
Float(bits) | BigInt { sign, limbs }     cold descriptors or literal-area objects
Pid | Port | Ref | MagicRef              identity descriptors (local internal identity;
                                         wire identity fetched lazily, S2 J7)
Fun { header, env }                      fun descriptor, children as words
FlatMap { pairs }                        canonical key/value children
Hamt { store }                           immutable store plus resident origin overlay
NativeRecord { header, fields }
```

Direct objects are read through the same `LiveB5Source` accessors the
collector uses (`direct_root_word`, `start`, `record_pointer`), with the S2
child rule: range test in release, exact start as a debug assertion. A literal
word (Part E) is an external word naming an original source in a literal-area
slot cohort. Children name the appropriate source slot and original offset,
or are immediates (3.5.1); the kernel sees the same execution-word encoding.
`is_same` is word equality within one segment, exactly OTP's pointer test,
and it short-circuits shared subgraphs and repeated literal edges.

Nothing in the kernel projects a `RegionSetTermRef`, builds a
`LiveRegionSemanticSource`, reads wire identity for a non-identity node, or
touches an atomic.

#### 3.1.3 Algorithm

The structure is OTP's, transcribed:

- **Equality.** `tailrecur`/`term_array`/`pop_next` of `eq()`: a cons chain is
  followed in a loop, pushing the tail pair only when the heads differ by word;
  tuples and flat maps push one `TermArray { left, right, index, len }` frame
  for the remainder instead of one frame per field (`utils.c:1486-1529`).
  `==` differs only at numeric leaves (`scalar_equal_with`,
  `semantic_kernel.rs:103-138`, is reused).
- **Order.** `erts_cmp_compound`'s operation stack (`utils.c:1658-2600`),
  including the flat-map atom-key phase (`compare_flatmap_atom_keys`,
  `:1536`) and the two-phase hashmap minimum-key search
  (`HASHMAP_PHASE1_*`/`PHASE2_*`). DREAM's flat maps are term-sorted
  (`term_to_binary.rs` module comment), so the flat phase compares positionally.
- **Maps.** Equal size is checked first. Flat against flat: positional over
  keys, then values. HAMT against HAMT: positional in iteration order (R3).
  Flat against HAMT of equal size, which OTP never meets: for each flat key in
  order, look it up in the HAMT with `key_hash` and the exact kernel, compare
  values with the requested relation; any miss is unequal. For order, a
  mixed or HAMT pair materializes a sorted key index in the workspace
  (`RelationStack::keys`) and then compares as two sorted sequences. Map keys
  always compare exactly (OTP; `semantic_kernel.rs:409-414` already does).
- **Hash.** `make_internal_hash` over the same nodes, with the existing
  portable hash constants and the existing atom and integer rules. A map key
  lookup is `key_hash` plus HAMT descent plus exact equality: no slice, no
  bound.
- **No memo.** There is no seen-set. Two independently built DAGs with heavy
  internal sharing cost what they cost in OTP. Word identity catches every
  shared subgraph within one heap.

#### 3.1.4 Stack and workspace

`RelationStack` is part of the S3 per-scheduler `EffectWorkspace`: a `Vec` of
16-byte frames and a key-index `Vec`, filled fallibly at slot entry with 256
frames, grown with `try_reserve` on demand, and trimmed at slot end above
64 KiB (reversible policy, ADR 0051). A process-BIF call, a native helper and
the interpreter all borrow the same stack because one slot runs one relation
at a time. Growth failure returns `StackExhausted`; the caller raises the
process's `system_limit` the way OTP's allocator failure would end the
operation, and no partial state exists to unwind.

#### 3.1.5 Reductions

The kernel charges nothing. `=:=` as an instruction charges what the
instruction charges today for immediates (nothing, `lexical.rs:1495-1500`);
as a BIF call it charges the BIF call's one reduction, which the scalar path
already does (`cmp.rs:276-281`). The compound path changes from engine work
units to exactly that. `lists:member/2`, the key family and the map BIFs
keep OTP's per-cell or per-entry rates (Part C); their element comparisons
add nothing.

#### 3.1.6 What is cut over and deleted

- `cmp.rs`: every relation BIF becomes a direct call. `ComparisonSeed`,
  `ComparisonContinuation`, `ComparisonTerminal`, `bounded_equality`,
  `bounded_compound_exact_equality` and `COMPARISON_WORK_PER_SLICE` are
  deleted.
- `inline_exact.rs`: `exact_equal_bounded`, `exact_equal_activated_bounded`
  and the bounded map query become unbounded kernel calls;
  `RegionSetInlineMapQuery::Undecided` is deleted.
- `semantic_kernel.rs`: `semantic_values_equal_bounded`, `InlineWork`,
  `INLINE_EXACT_WORK`, `INLINE_EQUALITY_STACK` and the inline hash frames are
  deleted. `semantic_equal_using_budget` and its SipHash seen-set stay only for
  detached Store-to-Store comparisons that do not involve a process heap
  (persistent-term `put_new` equality and ETS key equality, both off-heap),
  and are reimplemented over the same OTP algorithm without the memo in a
  follow-on owned by those crates.
- interp `lexical.rs`: `inline_exact_equality`, the relation purposes of the
  lexical semantic workspace (`ExactEquality`, `EquivalentEquality`,
  `ArithmeticOrder`, `TotalOrder`, `ExactHash`, `MapMembership`,
  `GetMapElements`), their barrier, `LexicalSemanticService` exits and
  `charge_lexical_semantic_work` for relations. The workspace keeps only the
  map-update settlement purposes, which are not relations.
- `dreamvm-error` `YieldingResumeContext::advance_semantic_pair` and every
  implementation (sched `yielding.rs:2060-2097`, the message-trace primitive at
  `crates/dreamvm-sched/src/selected_message_trace_primitive.rs:171`) become a
  non-yielding `relate(left_root, right_root, relation)`.
  `ResidentYieldingSemanticPair` and its owner-transfer flight
  (`yielding_roots.rs:504-720`) are deleted.
- `dreamvm-bif-traits` `TermRef::exact_equal_bounded` is deleted;
  `exact_equal`, `equivalent_equal` and a new `compare` are kernel calls. The
  surface inventory is regenerated.
- The map-update candidate engine (`owner_map_semantic.rs`) keeps its
  settlement role, and its key comparisons call the kernel instead of the
  lexical sources.

#### 3.1.7 Native helper

Under S4, generated code tests immediates inline and calls helpers for compound
words. The kernel is non-collecting and cannot fail except by malformed
storage or stack exhaustion, so it is a helper by S4's classification rule.
S5 appends ordinal 10, `RELATION(op, left, right)`, to the helper table for
compound `is_eq_exact`, `is_ne_exact`, `is_eq`, `is_ne`, `is_lt`, `is_ge` and
the relation BIFs. The table is append-only within ABI 4.0 (S4 2.4), so this
is a catalog entry, not a product change. Law: zero native exits per
compound relation on the S4 fixture set.

### 3.2 Part B: fenced continuations

#### 3.2.1 Which BIFs are fenced

The rule is OTP's, per BIF: a DREAM continuation runs fenced exactly when its
OTP counterpart calls `erts_set_gc_state(p, 0)` before trapping. Those that
OTP traps with plain term arguments keep the rooted protocol, because their
trap state is a set of ordinary roots in OTP too.

| BIF | OTP trap state | S5 |
| --- | --- | --- |
| `term_to_binary/1,2`, `term_to_iovec/1,2` | GC disabled (`external.c:1444-1474`) | fenced, raw frames (3.2.4) |
| `external_size/1,2` | synchronous; a size-walker yield is an internal error (`external.c:2181-2231`) | synchronous immutable size walk, no fence or traversal reductions |
| `binary_to_term/1,2` | GC disabled (`external.c:2117-2122`) | fenced, claimed tail (3.2.5) |
| `binary:match/2,3`, `matches/2,3`, `split/2,3`, `replace/3,4` | GC disabled (`erl_bif_binary.c:1470-1535`) | fenced search, one-step build (3.2.6) |
| `list_to_binary/1`, `iolist_to_binary/1`, `list_to_bitstring/1`, `iolist_size/1`, `iolist_to_iovec/1` | GC disabled (`erl_iolist.c:764-1265`) | fenced, raw frames |
| `binary_to_list/1,3`, `bitstring_to_list/1` | GC disabled (`binary.c:201-300`) | fenced, claimed tail |
| `erlang:'++'/2`, `erlang:'--'/2` | GC disabled (`erl_bif_lists.c:270-345`, `:1035-1095`) | fenced after an inline prefix (Part C) |
| `maps:merge/2`, `erlang:phash2/1,2`, `persistent_term` traps, `ets` select-replace, YCF-driven BIFs | GC disabled | rooted today; converted by their owners with a consumer, using this protocol |
| `length/1`, `lists:member/2`, `lists:reverse/2`, `lists:key*` | trap with term arguments | rooted after an inline prefix (Part C) |
| every I/O, socket, file, crypto and trace continuation | not data walks | unchanged |

#### 3.2.2 The fence

```rust
// dreamvm-gc, heap.rs: inside the S2 ProcessHeapPolicy
pub(crate) struct HeapFence(Option<NonZeroU64>);   // serial of the live fenced continuation
```

- **Set at real suspension.** The seed and admission retain only argument
  root IDs, never unprotected words. The first resume captures words under
  the actual owner's immutable read loan and does useful bounded work. If
  that work retains frames across the callback, the heap and holder arm the
  fence before relinquishing their exclusive borrow. Zero-work setup
  transitions are not a reason to fence or trap. A first activation that
  completes leaves the heap unfenced.
- **Exact join.** Reuse the yielding wrapper's existing nonwrapping generation
  as the serial. Its claim also names the actual heap through a weak
  `RegionRootScanIdentity`; a serial alone can match a different process.
  Every resume checks the current heap publication and serial under the
  canonical lease. The heap policy owns movement exclusion. The resident
  holder retains the claim even while its continuation body is taken out;
  it is not a second heap owner, cached readiness flag or shared atomic.
- **Entry points refuse while set.** Every mover named in F1 checks the fence
  first and returns `Fenced` with nothing changed: stopped collection of
  every kind, stopped growth, moving installs and imports, cold-slot
  installation outside the continuation's claim, and the nonmoving tail
  append when the caller is not the continuation. The encode consumer has no
  heap writer. Gate both scoped and direct `ProcessHeap` collection, literal
  copying, install preparation and commit, moving builds, map transactions,
  writable-binary settlement and message imports. `with_parts` alone is not
  a complete gate: `scope_install`, `scope_build` and `scope_map` also obtain
  `region.owner_mut()` directly, and fitting cons/tuple appends bypass that
  guard. Preserve original source receipts on refusal. Read-only projection,
  observation and qualified copy-out may proceed without changing the source
  owner. A mutable signature alone does not classify an operation as a mover.
- **Requests are deferred, not dropped.**
  - Post-dispatch and system-task GC seats (`run_loop/mod.rs:6829-6880`,
    `PendingGc::SystemTask`) stay saved while fenced and run when the fence
    lifts, in their original order, before the next instruction, as OTP's
    `save_gc_task` and `erts_set_gc_state(p, 1)` do (`erl_process.c:10827-10835`,
    `:11841-11870`). `erlang:garbage_collect/1,2` replies after the deferred
    collection runs.
  - Slot-boundary pressure collection is skipped while fenced; the pressure is
    re-evaluated when the fence lifts.
  - Purge scans and literal-copy requests (Part E) are saved the same way
    (`beam_bif_load.c:1018`, `:1136`).
- **Deliveries stay out of the heap.** Refuse both S3 direct publication and
  its `commit_owner_local_send_copy` fallback, which otherwise copies into the
  same receiver heap. Use the ordinary detached arrival producer instead.
  Intake retains original owned message sources without importing them.
  Message counts and arrival positions remain authoritative.
- **Signals still progress.** A fenced owner folds control signals in order.
  DOWN, CHANGE, trapped EXIT and PortExit currently build a message in the
  target heap; alias payloads and deferred-message builders have their own
  installation paths. Change these consumers together: publish their owned or
  deferred mailbox carrier at the original position, apply relationship
  effects once, and postpone receiver-heap materialization. Cover both already
  resident signal roots and newly staged recipes that have not been imported.
  Reuse the existing deferred-builder root visitor and arrival carrier rather
  than a second inbox or unrooted retained recipe. Subsequent control service
  may pass an already converted message, including its unfinished builder,
  without passing an earlier unprocessed control signal.
  The current builder admission appends a fresh signal and its final publisher
  supplies an Undefined token on the ordinary lane. Those are not suitable
  unchanged: preadmit replacement at the original fold position and preserve
  priority, sequential-trace token, monitor-DOWN metadata, message counts and
  fragment credits. Move the original rooted source into that builder once;
  refusal preserves the original signal and effects. Its roots join the
  existing builder census after unfencing as well as during owner transfer.
  Introspection must likewise use an immutable snapshot and owned reply;
  its current request import and target-heap answer build cannot run fenced.
  A front `Retry` combined with the run loop's pending-signal veto would
  deadlock the codec and block later kill or suspension. Pending-message and
  deferred-GC work therefore cannot by themselves veto codec resumption.
  OTP's message allocator chooses fragments while GC is disabled
  (`erl_message.c:638-650`); it does not stop processing all signals.
- **Explicit completion and cancellation.** No token destructor can clear a
  separately owned `ProcessHeap`. The actual heap and resident holder join to
  release the exact claim after all raw frames, map cursors and read loans
  have retired. A body error or unwind retains that claim in the holder until
  cancellation. Release before building an exception or beginning exit work
  that may move the heap. Withdraw executable or owning continuation sources
  into the existing terminal retirement custody so their destructors run
  outside resident and heap guards. Cover active exit, parked owner close,
  applied-child cancellation, halt and unwind recovery, not only normal
  `Complete`. OTP re-enables GC before system-task exit cleanup
  (`erl_process.c:14392`).
- **Owner transfer.** A fenced resident may be transferred: transfer moves the
  `ProcessHeap` handle without copying words, so the continuation's words stay
  valid and the fence moves with the heap. The existing heap install already
  requires the same publication. Extend the yielding holder's existing
  custody to move its claim unchanged, validate the join on destination
  restore and source rollback, and never project while in flight. A Fiber's
  applied BEAM child uses this same Task boundary; the coroutine stays parked.

#### 3.2.3 The protocol

Keep the existing `ResidentYieldingBif`, Task and selected resume destination
as the owners. Extend that boundary only for the real encode consumer; a
separate general continuation registry or context framework is unnecessary.
Its lexical encode reader joins the original argument roots, exact heap
claim, current process reduction authority and existing non-heap codec
services. Open one immutable `RegionSetTermReadLoan` for the slice. Child
capture is qualified by that owner and source; raw bits do not independently
grant a term view. No read loan or Rust reference survives the slice.

The work budget comes from this invocation's actual `task.interp.fcalls`,
after the original call debit, through the selected resume destination.
Capture it on the first encode resume, including before option parsing, and
move the same receipt from initial setup into traversal and finalization.
The readonly owner accessor reads only fcalls: it must not project or validate
the source or arm a movement claim before option validation. Pinned OTP parses
all options before entering term sizing, and that parser bills no per-option
reductions. Completed option progress may coalesce within the bounded resume;
actual refusal or a host boundary yields at zero debit without refilling the
saved allowance. OTP
uses `ERTS_BIF_REDS_LEFT(p) * TERM_TO_BINARY_LOOP_FACTOR`
(`external.c:2441`). Add the missing purpose-bound accessor at that authority;
do not seed a continuation with an arbitrary fixed quantum or use the
process's cumulative reductions as remaining work. A first slice invoked
directly through `NativeCall` must receive the same original call budget,
rather than a constant in the seed.

Distinguish a real encoding-work trap from completion. OTP's `RETURN_STATE`
uses `BUMP_ALL_REDS(p)` (`external.c:2466-2474`): when size or encode work
actually traps, exhaust that invocation's actual remaining `fcalls` once.
On general size/encode completion, charge its actual
`(initial_reds - reds) / TERM_TO_BINARY_LOOP_FACTOR` work
(`external.c:2574`). Keep the small-simple fast path's explicit one-reduction
debit (`external.c:2524-2535`), rather than applying the general formula to
it. Settle through the existing yielding step/accounting path, preserving
the original call debit. Setup transitions and host-buffer chunks are
implementation progress within this budget, not semantic traps entitled to
consume a fresh whole budget.

A fenced continuation's frames hold `ExecutionWord`s and integer cursors, no
`YieldingRootId`. Its seed admits the BIF arguments once into the root slab, as
today, so that the trap arguments stay roots for error reporting
(`ERTS_BIF_ERROR_TRAPPED*`) and for the final result install; nothing else
enters the slab during the fenced walk. On every resume the destination
qualifies the heap/holder join above, and the continuation projects its words
as children of the qualified owner (S2 range rule). This is the ADR 0041
amendment: words held by a fenced continuation are interiors of an owner that
has not moved since they were read.

Completion changes the actual codec state to an output containing only owned
bytes, immutable binary backing leases and scalar metadata. Discard every raw
word and cursor, end the read loan, then explicitly lift the fence. The
ordinary result/exception installer may now collect under its complete root
inventory. Installation refusal retains that output state and the original
argument roots, never a stale raw-word state or an encoder to replay.
Retaining or restoring a continuation after a paid work trap preserves its
existing progress and paid receipt; it cannot bill that invocation's whole
budget again. Output/install retries retain the current owned output and its
settled encoding charge. They neither re-encode nor masquerade as another
encoding-work trap. Use the existing resume and output/result states to
preserve these receipts, without another protocol variant or accounting
authority.
Already accepted GC, purge and literal-copy work stays in its original
holders, runs before the next ordinary instruction and replies only after its
real completion. Do not leave a deferred `PendingGc::SystemTask` on the normal
resume-blocking path while the codec still owns the fence.

#### 3.2.4 Encode

Frames retain words and integer progress on a continuation-owned `Vec`:

```rust
enum EncodeFrame {
    Value(ExecutionWord),
    TupleRest { tuple: ExecutionWord, next: u32, arity: u32 },
    ListRest(ExecutionWord),                 // the remaining tail
    FlatMapRest { map: ExecutionWord, next: u32 },
    HamtRest { map: ExecutionWord, cursor: HamtProgress },
    FunEnv { fun: ExecutionWord, next: u32 },
    End,
}
```

This is a state-shape sketch, not a selected enum size or a new cursor
registry. A HAMT cursor must own inert traversal progress and rejoin its
original immutable store on resume; it cannot retain a borrowed iterator.
The current HAMT provider can also own detached base entries whose children
have no process execution word. Those values retain the original resident
map word and the provider's physical entry checkpoints. A Fragment child
keeps its resolved physical coordinate under that same entry and publication
plan; ordinary tuple and list depth does not extend the Store route. Only
entering a nested Store adds another checkpoint. No Fragment word is cast to
an execution word, and these coordinates retain neither a backing owner nor
a borrowed source. Each slice reconstructs its reader from the fenced map.
Ordinary maps emit original flat key arrays forward and physical HAMT routes
in reverse. A resident hybrid merges its disjoint Store and overlay heads by
original route hashes, using exact key comparison only for a hash collision.
Physical Store checkpoints remain distinct from ordinary flat-lineage
snapshots and rejoin through the same explicit physical view. An activated
Fragment map borrows its already published Store from the original semantic
forest. If that HAMT has retired and only the immutable Fragment pair array
remains, the array is the current provider, including its already published
flat loader order where present. Canonical semantic schedules do not become
physical traversal order, and the encoder retains no retired HAMT graph.
Ordinary encoding and size-only traversal stream the original cursor one
pair at a time, keeping only the active key/value and nested frames. A paid
pending bitmap entry survives a real trap without provider replay; its key
and value complete before selecting another pair. Only deterministic encoding
collects the complete pair bank.
Only `deterministic` sorts retained raw pairs with the synchronous relation
consumer, under the same fence rather than a resident map snapshot. Flat-map
sort work is charged when OTP uses its real encoding context; the existing
simple encoder keeps its one-reduction completion.
Ordinary HAMT bytes depend on the runtime's private routing hash. Pinned OTP
specifies no representation guarantee for that mode. Deterministic bytes
remain exact differential controls, while ordinary tests prove real BEAM
roundtrip equality, wire geometry and the original physical-provider walk.

Deterministic sorting follows pinned OTP's `utils.c` quicksort branch, cutoff and
YCF work rules. Its pivot seed includes the temporary pair allocation and
comparator addresses. Above 128 entries OTP adds scheduler randomness, so
same-input reduction totals are runtime dependent, rather than a fixed
cross-VM constant. DREAM uses private allocation/comparator address material
through OTP's hash for that extra seed, without another random generator or
public counter. At most 128 entries use OTP's extra seed of one. Addresses
are entropy only, never ownership or projection identities. The selected
seed, partition cursor and paid trap debit survive yields unchanged. Stable
cases retain exact reduction assertions; randomized cases require equivalent
bytes and source-correct selected work and trap rules.

Internal map work counts newly entered actual bitmap containers, excluding
the logical head already charged by its term visit. Provider heads, resident
origin-overlay bookkeeping, collisions, checkpoint rejoin lookups add no OTP debit. DREAM's routing hash explicitly
has no cross-VM OTP bit contract, so a fixed same-input HAMT-node reduction
total is not established. This is a qualified current-physical-work rule,
not a fabricated OTP topology or a global exact-reduction claim. Stable
oracle cases remain exact, and resumed physical-provider tests count each
internal bitmap once without charging checkpoint replay.

Host-only retention and owned-output retries surrender physical scheduler
custody with zero debit. The original encode receipt keeps executed unbilled
work and its remaining allowance across that handoff, even if the scheduler
refills its slot quantum. A reduced current budget caps further work. If
control work exhausts the invocation below already executed debt, settle
actual whole reductions with ordinary signed-budget overshoot and retain
only the fractional remainder and traversal progress for the next actual
invocation. Neither that handoff nor setup is an encoding-work trap. Only a
real work trap exhausts its original invocation allowance, exactly once.

The writer is unchanged: `dreamvm_etf::SelectedEtfEncodeStream` writes off
heap, so encoding never grows the heap. Large bignum limbs are copied into the
stream directly from the descriptor. HAMT iteration holds an immutable store
cursor. `MapDrain` and `MapEmit` with their map snapshots, `ListScan` and its
`Vec<YieldingRootId>`, and the per-value `etf_term_class` owner re-entry are
deleted for this consumer. List sizing and byte eligibility retain a source
word, tail cursor and count, then emit from the unmoved list; they need no
per-head root vector. Other rooted BIFs keep their own current slab/snapshot
consumers. General completion uses OTP's loop factor
(`TERM_TO_BINARY_LOOP_FACTOR = 32`, `erts/emulator/beam/dist.h:250`); a real
encoding-work trap consumes the invocation's remaining budget as specified
in section 3.2.3. Preserve the small-simple debit and already-paid progress
across retention or output retries. Changing storage does not authorize a
new debit or fixed slice charge. Host retention, including finalizer Copy,
also preserves the original invocation's unspent cap across compression's
phase boundary. Pinned `external.c` settles loop/hash whole reductions before
compression, then separately floors produced output bytes times 4000 divided
by 262144 on compression completion or fallback. Loop/hash fractions never
become compression output work. The same receipt retains the remaining cap,
capped again by current fcalls after control work; a physical scheduler refill
cannot increase it. Only actual work exhaustion/trapping or terminal completion
ends that saved allowance. Pending compression exhausts its saved invocation
cap once, not a fresh quantum obtained merely by copying host buffers.

`term_to_iovec` retains true scatter payloads in the same encoded chunk owner
without reading or flattening their bytes. A byte-aligned partial-bit source
retains its whole-byte prefix and reads only the bounded trailing bits into
one masked copied byte, as pinned `external.c` does before `store_in_vec`.
Its shrunken output prefix never claims the original full-source descriptor.
Local hashing, compression and unaligned fallbacks retain the payload work
required by OTP.
A linear output cursor copies only framed copied spans into the existing common
iovec arena; refusal to admit its shared owner preserves the original vector
allocation and cursor, without recopying paid progress. Arbitrary retained byte
owners stay in the same completed finalizer until post-lease body retirement.

Whole-source output elements must preserve the original binary descriptor,
not merely its backing. During raw traversal the existing scatter output table
retains inert original coordinates alongside payload ranges, without adding
slab roots. Only after traversal completes does the same immutable reader
qualify the complete original word batch for the existing holder's output root
bank. Slab slots, occupancy entries and output IDs are all admitted before the
first allocation-free insertion. Original Fragment output roles retain their
literal provenance in the same continuation and use the ordinary qualified
importer. Existing resident roots precede imported roles in the canonical
complete-root build map. General nonliteral Store children require the shared
map import producer's resident-origin conversion; backing equality cannot
satisfy descriptor identity for those children.

Successful output admission clears every raw output coordinate before the
reader ends and the joined heap/holder claim releases in the same lease.
Capacity refusal retains the completed stream and its exact receipt in terminal
admission progress; retry only requalifies and admits output, without replaying
traversal or serialization. Raw-walk checkpoints retain the original constant
root census. Completed ordinary output installation may retain promoted output
roots, which remain in the complete inventory through movement, refusal,
owner transfer and cancellation. Unexpected release failure retains the same
completed owner and root IDs for cleanup. Partial source ranges keep their
independently owned byte geometry and use the ordinary binary-range builder.

`external_size/1,2` uses the same immutable traversal rules synchronously,
with its size-only stream and exact option validation. Binary sizing reads
only the qualified bit extent; bignum sizing reads the admitted limb count
and actual high limb. Neither walks the payload to count it. String sizing
first proves byte eligibility and a proper tail through the original list,
then counts the admitted bytes without rereading the list. The encoding pass
reads actual limb and string payloads, and binary payloads except where the
qualified ordinary scatter output retains the exact source bytes directly. It retains no
continuation, fence, output bytes or traversal debit. OTP's size functions
pass a null work counter and reject an unexpected yield; they are not members
of the trapping encode protocol. Its scalar result still uses the ordinary
result installer after the immutable read ends.

Fence enforcement and these production consumers form one acceptance
boundary. Require zero per-child slab roots and resident map snapshots during
encoding, zero movement or receiver imports while fenced, no fence for a
first-slice completion, exact wire/options/reductions, and ordered progress
under messages, converting signals, suspension, system GC, purge, transfer,
exit and result-install refusal. A fence-only precursor does not close it.

#### 3.2.5 Decode

Decode keeps its two stages and gains a claimed tail:

1. **Recipe.** `SelectedEtfDecodeSession` turns bytes into a
   `SelectedEtfTermBuildRecipe` off heap, in byte-budgeted slices, as today.
   The input binary is an admitted argument; its bytes are re-derived from the
   segment once per slice.
2. **Claim.** The recipe's word and cold-slot counts are known exactly
   (OTP's `decoded_size`, `external.c:2023-2030`). The continuation claims that
   much young tail and cold capacity in one step. If the young tail lacks the
   room, the claim is placed as fragment-placed young words, the B5 analogue
   of OTP's heap-fragment preallocation (`HeapObjectPlacement::Fragment`,
   `storage.rs:1782-1800`), and B5 grows physically before the fence is set if
   the allocation itself lacks the capacity. Growth is not a collection and
   changes no policy number.
3. **Fill.** The recipe is written into the claim in slices, holes patched as
   OTP's `dec_term` patches them. Positions are indices into the claim. Nothing
   is published, so a failure, `badarg` or kill discards the claim with no
   rollback: `young_len` and `cold_len` never moved.
4. **Publish.** One descriptor store publishes the claimed words and slots
   together, after which the fence lifts and the result word is installed.

The chunked rooted install, its per-chunk root admission and precharge
(sched `yielding.rs:412-560` for this purpose), and the `DecodeReady` plan
session are deleted for `binary_to_term`. Socket and port delivery keep their
detached install (they are not process continuations).

#### 3.2.6 Binary search and split

Search state is integer offsets into the subject, which is an admitted
argument; the matcher (`selected_match_scanner`) is plain data. The result
build counts parts first, reserves `parts * (window words + 2)` once through
the S2 reservation, and writes sub-binary windows and cons cells directly.
Every window shares the subject's lease descriptor, so no cold slot is
created. `prepend_binary_part` and per-part `install_term_plan` are deleted for
this family, as is `PARTS_PER_BUILD_SLICE`. Rates are OTP's loop factors
(`AC_LOOP_FACTOR` and `BM_LOOP_FACTOR` 10, `MC_LOOP_FACTOR` 8,
`erl_bif_binary.c`) through the parity lane.

#### 3.2.7 Iolist family and `binary_to_list`

`iolist_size` and the `list_to_binary` family walk with an explicit
`Vec<ExecutionWord>` stack of pending tails and write bytes off heap, then
install one binary. `binary_to_list` claims `2 * n` words and fills cons cells
from the end, as `binary_to_list_chunk` does (`binary.c:201-260`).

### 3.3 Part C: inline prefixes

One law: a BIF whose OTP counterpart walks inline within
`ERTS_BIF_REDS_LEFT(p) * rate` does the same, under the segment, before
creating any continuation. Past the bound it starts the continuation with the
walk's cursor and charges what OTP charges at that point.

| BIF | Rate | On completion | Past the bound | Continuation |
| --- | --- | --- | --- | --- |
| `length/1` | 16 cells per reduction | `BUMP_REDS(cells / 16)` | `BUMP_ALL_REDS`, trap with `{rest, count, original}` | rooted, `erlang:length/3` frame |
| `lists:member/2` | 16 | `reds_left - max_iter / 16` | trap with `{term, rest}` | rooted |
| `lists:reverse/2` | `CELLS_PER_RED` | cells / rate | trap with `{rest, acc}` | rooted |
| `lists:keyfind/3`, `keymember/3`, `keysearch/3` | `10 * CONTEXT_REDS` iterations | none beyond the call | trap with `{key, pos, rest}` | rooted |
| `++`, `--` | OTP's `append_start`/`subtract_start` budgets | per OTP | fenced continuation | fenced |
| `binary:split`, `match`, `matches` | loop factor | per OTP | fenced continuation | fenced |
| `iolist_size`, `iolist_to_binary`, `list_to_binary` | OTP's iolist budget | per OTP | fenced continuation | fenced |

The prefix needs the remaining budget, which a continuation cannot see today
(`stdlib.rs:261-264`). `NativeCall` gains `remaining_reductions()`, read from
the slot's `fcalls` for interpreter calls and from the frame context's
reductions for S4 helpers. With it, the existing continuations also size their
first slice from the remaining budget rather than 4,000, which is OTP's rule.
The other lane's generic yielding-reduction fix supplies the per-slice charge;
S5 supplies only the inline prefix and the budget accessor.

Under S4 a BIF with a refusable inline prefix is helper-callable (S4 2.4), so
`length/1` and `++` on short inputs stop exiting native code as soon as both
land.

### 3.4 Part D: physical Old-preserving Minor

#### 3.4.1 Physical layout

The physical-owner conversion is integrated: independent safe storage under
one `RegionSetOwner` replaces the former coallocation. The ordinary Minor path
now preserves its source core and existing Old direct buffer and cold records.
ADR 0058 grants no new unsafe permission.

Preparation rewrites the complete root inventory, builds the Young survivor
buffer, and stages Old direct and cold-field patches, slot metadata, dead-slot
generations and index capacity before commit. Commit retains the original core,
Old direct backing when present, and stable cold ordinals. If the Old direct
buffer has zero capacity while Old cold owners exist, preparation reserves the
first direct Old buffer for the selected Young capacity and installs it in that
same core. An already allocated Old buffer keeps its reservation through
in-place Minor. Dead Young cold records become vacant slots. `cold_len` remains
the directory extent; occupied records, Young enumeration and the LIFO
free-slot index remain separate.

When Old direct capacity is nonzero, the physical reservation invariant is
`old_len + young_len <= old_capacity`. Both lengths are physical extents, so
Fragment and literal-excluded direct words count. A fitting Young tail keeps
Old storage. A miss uses the existing complete-root stopped growth and grows
the Old reserve geometrically to cover the required extent. This reserve is
independent of semantic Minor/Major policy and heap debits.

The owner now keeps an O(1) committed stock for the existing ordinary
heap-word census. Collection publication reuses its exact marked totals;
other replacement paths without those totals seed the stock from the census.
Fitting direct and cold appends add their selected shallow charges, and
literal-origin or unread-graft changes recensus complete literal reachability
before readers see the new stock. This retains literal descendant sharing and
the ordinary versus combined unread-root query. Ordinary ProcessHeap
observations, the old-full gate, contiguous slot pressure and on-heap admission
now read this stock through their existing APIs. Fresh Fragment words remain
visible in the message-buffer extent and outside contiguous admission.
Root-filtered unread observation still performs the exact
combined-minus-ordinary reachability query. Current census coverage is limited to direct objects, normalized
BigInts, two-word Floats, ordinary Ref/PID/Port identities, Fun, FlatMap and
owned BinaryLease shells. Borrowed literal leases and literal-reachable
descendants contribute zero. MagicRef, Resource, MatchContext, MapOrigin,
NativeRecord and HAMT records remain uncharged here; this is not complete OTP
heap accounting. The preserved census is its test and replacement-publication
oracle. These stocks do not remove conservative Old tracing or make the
replacement Minor collector young-only.

The physical Minor cut remains conservative: every occupied Old direct object
and cold record is still an implicit root whose children are traced. It retains
unreachable Old garbage and therefore removes Old relocation from the commit,
not the O(old) traversal or Old semantic and binary-lease charges. Full and
Hibernate retain their replacement collection paths.

The old unread MapOrigin regression manually ages a legacy cold record. It
proves that the private graft writer can change that constructed record, not
that current admitted producers create an Old-to-Young edge. The current
production audit finds no cold process HAMT birth; remove the unreachable
families and audit actual direct-field, NativeRecord, Fun and MatchContext
Message/Fragment writers before choosing a barrier.

The candidate now passes per-entry committed placement and selected carrier
receipts to collection. Requested on-heap incorporation and effective admission
during queue conversion remain distinct. Retained off-heap cohorts keep their
Fragment placement; ordinary on-heap and matched cohorts follow incorporation.
These consumers have focused controls; they do not establish young-only Minor.

The retired coallocation made young growth change Old's physical offset.
Independent buffers remove that constraint, and the physical Minor commit now
keeps existing Old storage and cold ordinals. The collector still enumerates
occupied Old objects and records as implicit roots. The remaining cut is
correct young-only collection, complete accounting and stable metadata growth,
not another raw-owner replacement.

OTP 29.0.5 `erl_gc.c:1430-1464` creates an old block when needed, then admits
Minor from its free space and old binary-vheap limit. It independently sizes
the new young block from `stack_size + max(size_before, need)`. Young growth
is not a reason to move the existing old block or select Full.

The selected current core has:

- one stable boxed core containing the existing publication marker and
  storage geometry;
- independent initialized owned word and packed-start buffers for young and
  old storage, using the existing allocator-aware safe `Vec`/`Box` primitives;
- one independent safe cold-slot vector whose occupied payload is a typed
  record, with the existing slot generation and placement; and
- the ordinary stopped-root contract.

The existing weak `literal_origins` move unchanged into the core while their
current producers and readers remain active. Physical Old-preserving Minor
retains those origins, semantic graphs, HAMT Store/overlay ownership and
logical work receipts while keeping stable cold ordinals and separately
enumerating Young slots. Full and Hibernate retain replacement collection.
There are no promotion chunks or new per-node custody records.

Young replacement never resizes the existing old buffers. Cold words name a
slot and checked field offset, not a record address. Ordinary cold admission
can therefore grow its vector after lexical loans end without rewriting old
words. Minor needs no new cold slot and never grows that vector. Stable cold
pages, a box per record, another owner and a range registry are unnecessary.
Record packing remains private; an unmeasured density or speed improvement is
not claimed.

The complete literal-area cut in Part E precedes a later young-only Minor, not
the physical preservation path. Current
module and persistent-value origins exclude arbitrary copied bodies from
semantic occupancy, while those bodies still occupy process direct words.
They admit no finite physical-old reservation derived from OTP's old block.
Moving those producers, carriers and release consumers to literal-area slots
deletes `literal_origins` before Minor can retain any old origin entry. The
existing replacement Major and subsequent literal-copy transaction already
provide the release boundary; they do not require preserving Minor.
Repeated literal fetches and projections must retain one canonical slot cohort
for the same area, including when it is old or a lookup hint is evicted.
Ordinary producer lookup may inspect old slots; Minor does not perform that
lookup. Existing literal and iovec identity differentials remain acceptance
requirements through this producer cut.

Off-heap unread graphs need the same physical/semantic distinction. The
current mailbox stores owner words in both modes and subtracts exclusive
unread words from heap admission. Both collectors must keep those exclusive
graphs in the young suffix above the high-water mark until receive, rather
than promoting them into an uncharged old block. Ordinary roots are traced
first, using the existing selected mailbox root range to distinguish shared
graphs. A transition from on-heap to off-heap must copy already-old queued
values through the actual ordered queue-mode conversion before this invariant
can hold; changing the flag alone is insufficient. OTP's
`erl_proc_sig_queue.c::handle_move_msgq_off_heap` copies such values into
message fragments without an extra collection. This conversion keeps one
Inbox and uses the same owner, complete roots and ordinary copy transaction.
It leaves replaced old originals occupied until Full and installs the new
unread copies above the high-water mark. Pending conversion retains its
ordered progress; Minor cannot use the new exclusion invariant before that
boundary completes. The inverse transition and later receive use the same
actual root and message-publication owners.

Once every physical old direct object has a charged semantic extent, its
fixed buffer can cover every promotion that the same OTP old block admits.
This prerequisite includes canonical zero-charge objects, not just literal
bodies and unread graphs. Today's `tuple_from_prepared_children` stages a
physical empty tuple; that is not proof of a charged OTP allocation. Pinned
OTP's `external.c` uses `ERTS_GLOBAL_LIT_EMPTY_TUPLE` for empty tuples and
empty map keys. The complete producer cut must represent zero-charge originals
outside process direct storage before relying on a semantic capacity bound.

For charged direct families, physical and semantic word extents are equal
except each binary window has one extra physical word and at least two
semantic words (`collection.rs::direct_object_heap_words`). The checked bound
`old_heap_sz + old_heap_sz / 2` therefore covers their complete direct subset.
It need not reserve direct seats for already promoted off-heap HAMT charges:
after the permitted young trace at old-block creation, let `P` be its actual
physical direct promotion, `S` its complete promoted semantic occupancy and
`R = old_heap_sz - S`. Reserving `P + R + R / 2` covers that promotion and
every later admitted direct promotion. Old semantic occupancy, including
garbage, never decreases before Full, so at most `R` semantic words remain
available. Checked arithmetic and the complete family proof are required.
The capacity bound does not select a density or growth policy; those need
evidence for the actual safe buffers and off-heap storage. New direct families
must preserve or revise it before admission. Literal release creates its
charged old block through the same rule. A real allocation refusal remains
an allocation refusal; physical shortage cannot masquerade as OTP escalation.

#### 3.4.2 The physical Minor commit

The selected physical path preserves the source core, its Old direct buffer
when allocated, and stable cold ordinals. It still traces all occupied Old
direct objects and cold records as implicit roots. Preparation rewrites the
complete root inventory, builds the Young survivors and promotion tails, and
stages changed Old fields, cold fields, metadata, vacant generations and index
capacity. When Old direct capacity is zero, the first direct Old buffer is
prepared only if a Young direct object is actually promoted. Every fallible
step precedes mutation.

Commit appends the prepared promotions to Old, installs the prepared Young
buffer, applies the staged Old and cold patches, and publishes cold age and
Young/free-slot indexes. Dead Young cold records become generation-qualified
vacancies; Old records do not move or become vacant during Minor. The original
Old garbage and its semantic and binary-lease charges remain until a permitted
Full or Hibernate collection. This physical cut removes Old replacement from
the Minor commit but does not remove Old tracing or establish young-only
collection. Complete-root replacement remains the boundary for ordinary tail
growth when Old's physical reservation is insufficient.

- **Provenance.** Direct decoding yields an address candidate. Compare it to
  the independently owned young and old ranges; derive the accessed value
  from the matched live buffer and checked index. Every reached coordinate
  retains exact-start and kind validation; cold references retain current
  slot occupancy, kind and offset checks. References that carry an expected
  generation also retain that comparison (3.5.1). A Minor stops at a validated
  old reference without reading its object words or children. Only young
  objects need forwarding. No integer reconstructs a pointer.
- **Rollback.** Preparation leaves source buffers, roots, slot generations,
  epochs and geometry unchanged. Prepared buffers and typed values own their
  initialized contents and retire on refusal. No raw uninitialized-storage
  writer or new unsafe primitive is selected. A commit invariant panic
  terminalizes the actual owner; a partially rewritten graph cannot resume.
  User destructors run only through the existing contained retirement path.
- **Young workspace.** The forwarding plan and queue are bounded by the
  current young graph, not old extents. The new young buffer belongs to the
  process and retains its allocation-origin handle. Scheduler workspace is
  only borrowed traversal scratch, never published process storage.
- **No hidden old walk.** Owner qualification, root admission, policy input,
  binary accounting, validation and retirement preparation must not call the
  current full-directory `LiveB5Source::open`, old reachability census,
  `literal_reachability_marks`, whole-source retirement-plan construction or
  post-copy full retrace. Their Minor consumers use the already committed
  owner geometry and young index. Shallow metadata qualification is bounded
  by the supplied roots and reached young fields, never old population. The
  independent full-graph property oracle stays test code.
- **Publication.** Prepare every clock successor and writable root slot
  before commit. The same owner and complete inventory publish all rewritten
  roots with the new geometry; segment qualification is invalidated normally.
  Old prefixes retain their allocations, addresses and contents. Normal
  allocation failure cannot select a different collection kind.

Graph tracing is bounded by the supplied root inventory plus live young
storage. Enumerating the young cold index and reclaiming dead young payloads
is separate young retirement work; neither phase traverses Old payloads or
censuses the Old directory. The current `RegionSetRootAdmissionView::admit` does not provide the proposed
metadata-only boundary. It calls `LiveB5Source::open_region_set_detach`, whose
`records: None` construction checks geometry without a cold-directory scan.
The separate `LiveB5Source::open` allocates and reconstructs every cold record.
Even the detach path calls `validate_external` and
`with_validated_external`, which project typed payloads and validate such
records as bignums, funs, maps and match contexts. Reusing either complete
opening or that payload-validation dispatch would violate the future law.

The safe-owner cut replaces admission with a lexical borrow of its published
marker, word/start slices and occupied typed-slot metadata. It validates the
existing `RegionRootScanIdentity`, decodes the word, and checks direct range,
alignment, initialized extent and exact Boxed/Cons start. External admission
checks the selected slot's occupancy, root-eligible record kind and legal
offset/shape; private map-origin and BinRef slots cannot escape as term roots.
Literal-source seats use the packed start metadata of 3.5.1. A reference that
actually carries an expected generation retains that comparison. Old storage
then stops before object-word or child projection. No B5 opener, record-plan
allocation, typed payload validator or graph census participates in this
path. The existing exact-locus rejection is retained for standalone and
collector root admission, with no per-root certificate or new registry.

Typed constructors and mutators must establish payload invariants before
publication; ordinary semantic readers still validate/project the selected
payload when they consume it. Moving that work to its real producer is part
of the complete safe-owner cut, not proof that today's B5 admission is already
bounded. Count shallow metadata qualification separately from traversal and
assert that neither hidden opener nor full typed validation runs during Minor.

#### 3.4.3 Cold slots

Cold slot indices and generations stay stable during Minor:

- The owner keeps one young-slot index for enumeration and membership, with
  `Fresh` or `Survivor` age and transient marks. Installation and reuse admit
  its storage before publishing the slot. Absence from this index means a
  qualified occupied slot is old; a Minor stops after bounded shallow
  qualification, without projecting its children.
- Evacuation marks a young cold slot live when a word reaches it and
  prepares its resident-child rewrites under `&mut owner`. After the scan,
  each listed slot either advances age and leaves the index once `Old`, or
  becomes vacant with an advanced `DescriptorSlotGeneration`. Its dead
  payload enters contained retirement and its slot joins a per-kind free
  list for reuse by the next installation of that kind.
- `Old` payload children are never visited. Reached words still qualify
  against shallow slot metadata. Old children cannot name young storage (G1).
- Exclusive off-heap unread slots remain young until receive, just like their
  direct objects. Shared ordinary slots retain ordinary aging.
- Literal-area seats retain, age and reuse their complete block as described
  in 3.5.3; no surviving member may lose a source seat needed by projection.
- Full and Hibernate collections compact cold slots and rewrite external
  words through the same safe owner. They rebuild the young index from their
  actual survivors, including the unread suffix; it is not implicitly empty.

Free-list heads and the young index's packing are reversible layout policy
(ADR 0051). The design fixes three invariants: a minor collection traverses no
`Old` payload children; a dead young slot and its record bytes are reusable
before the next Full; reuse advances the slot generation.

#### 3.4.4 Binaries and accounting

Binary leases already carry their generation; promotion moves young lease
bytes into `bin_old_vheap` exactly as the replacement collector does
(`binary_vheap_policy.after_minor`, gc `heap/collection.rs:1129-1133`).
Fragment-placed young words become heap-placed on evacuation
when they have been received. Exclusive off-heap unread objects retain their
separate fragment contribution and stay outside the promoted region.

The geometry model's old semantic top and the existing binary-vheap owner are
committed allocation authorities. Allocation, import, promotion, receive,
queue-mode conversion and Full supply their exact extent changes at the same
commit. Minor must not reconstruct old totals from descriptors or an origin
graph. Old unreachable occupancy remains until Full, as in OTP; excluding a
new unread copy does not subtract the abandoned original from the old top.
Mailbox exclusion marks visit only the young graph after 3.4.1's conversion
invariant, rather than tracing old ordinary and unread roots to compute a
shared-graph delta.

Physical accounting sums the boxed core, both word/start buffers, cold-vector
capacity, young index and owned record-child storage, preserving each
allocation's original allocator. It includes unpublished candidate buffers
while live. Binary backing and literal-area ownership keep their independent
shared-resource accounting. Exact Rust requested bytes do not become OTP
heap-size or allocator-block claims. Safe containers retain their own
deallocation authority; a Minor never reconstructs or retires old storage.

#### 3.4.5 Old-to-young edges

Every place DREAM could write a reference into an existing object:

| Mutation point | Can it create an old-to-young edge? | Evidence |
| --- | --- | --- |
| Writable binary append | No: appends bytes off heap past the published window | `storage.rs:694-706` |
| Match-context cursor | No: a scalar `Cell<u64>` | S2 J1, `storage.rs:836` |
| Cold-slot and record-byte reuse | No: reuse installs a new object; complete roots prevent legal stale references, and generation-bearing leases reject a mismatched generation | ADR 0041 reuse law |
| `update_record`, `setelement` | No: both copy | `dispatch/records.rs:755-761` |
| Destructive tuple update the compiler emits on fresh tuples | Not emitted by DREAM's lowering; OTP's JIT restricts its in-place form to tuples above the high-water mark | `erl_gc.c:578-582` |
| Flat-map merge reuses map2 and adopts map1's literal keys tuple | No young keys edge is allowed: admit and age the complete literal source cohort with the existing target before changing its keys word, preserving map2's identity | OTP 29.0.5 `erl_map.c::flatmap_merge` mutates `mp2->keys` when map1 has literal keys and map2 wins; abandoned process keys remain occupied until their next collecting generation |
| HAMT point update | Must not: a new map version shares original off-path nodes and owns the changed path | Selected Direct/Area writers preserve typed private links; property 8.4 qualifies age and shared interiors |
| Legacy Fragment Hamt/MapOrigin graft | A manually aged test record permits the write; no admitted cold-HAMT birth is identified | Delete unreachable cold-map families; this fixture alone does not require a runtime barrier |
| Admitted unread direct-field, NativeRecord, Fun and MatchContext grafts | Requires a producer/age audit before Old traversal is removed | Follow actual Message/Fragment publication, conversion and release in `storage/unread_literals.rs`; preserve the copy purpose and committed prefix on refusal |
| Process dictionary, mailbox, exception, apply, trace, yielding slab, deferred builders, native frame records | Roots, not heap objects | G4 |
| Literal areas | Immutable (L1) | |

Any later mutation point must either keep its target young or be listed here
with a remembered-set entry in the same change; property 8.4 runs every
mutation-point operation followed by a forced minor and a fresh-copy check.
Physical Old preservation retains the conservative trace today. Young-only
Minor needs an audit of actual admitted writers; a synthetic legacy edge does
not select a remembered set. Close a demonstrated edge at its producer or use
a narrowly qualified field rule.

#### 3.4.6 The OTP geometry model

`ProcessHeap`'s `young_limit`, `old_limit`, `max_heap_limits` and
`minor_gc_count` become one private model with OTP's fields:

```rust
struct OtpHeapGeometry {
    heap_sz: usize,          // HEAP_SIZE(p)
    old_heap_sz: usize,      // OLD_HEND - OLD_HEAP, 0 when absent
    old_top: usize,          // OLD_HTOP - OLD_HEAP, semantic words
    high_water: usize,       // HIGH_WATER - HEAP_START
    mbuf_sz: usize,          // fragment-placed young words
    gen_gcs: u16,            // GEN_GCS
    max_gen_gcs: u16,        // fullsweep_after
    need_fullsweep: bool,    // F_NEED_FULLSWEEP
    heap_grow: bool,         // F_HEAP_GROW
}
```

The inputs must cover every actually occupied OTP-charged allocation, with
its original sharing, generation and Heap/Fragment placement. The current ordinary observation reads committed selected-family stock in
O(1), with a separate census for root-filtered and replacement observations.
Resident direct map allocations have semantic extents; cold Hamt/Store backing
and other uncovered cold families still need complete sharing-aware accounting.
Do not restore a whole-heap walk in the ordinary stock consumer.

| Geometry input | Current size/ownership evidence and required coverage |
| --- | --- |
| Cons, tuples and binary HeapBits/SubBits | `direct_object_heap_words` distinguishes binary semantic extent from physical words; every actual shell and any canonical nonheap zero-word case must retain its producer's purpose |
| Bignums, floats, refs, PIDs and ports | Normalized limb extent, `FLOAT_HEAP_WORDS` and the identity's `beam_heap_words`; local immediate identities contribute zero |
| BinRefs and binary vheap | The original process-owned BinRef shell counts once, independently of payload sharing; retained payload credit and its young/old generation remain separate quantities |
| Magic refs, resources, local/external funs, match contexts and native records | `TermBuildNode::allocation_words`, `shared_copy_size` and the owning term/GC contracts identify current shell/zero-charge conventions; geometry must establish the retained extent and source purpose for each, including extensions without an OTP type counterpart |
| Flat-map containers and keys tuples | Count each actual container and original keys tuple once; a replacing point update can share keys, while equal key sequences alone do not prove the same keys allocation |
| HAMT heads, internal nodes, collision shells and entries | Physical-event formulas give OTP-shaped extents for the nodes visited, but current routing does not prove the pinned OTP topology; both routing and original shared process ownership must be established |
| Literal areas and private implementation records | Literal seats/area bodies contribute no process heap words after Part E; map-origin bookkeeping and other implementation bytes acquire no invented OTP charge |

The replacement is committed semantic occupancy owned by the same
`RegionSetOwner`, split into young, survivor, old and Fragment quantities.
It is not `committed_allocation_words`, an operation's `allocation_words`,
`flat_copy_hamt_words`, or a sum of whole Store sizes. Those describe different
copy/allocation work. Exact producer quantities can feed occupancy only when
the actual writer establishes which original allocation is new, reused,
shared or moved. Simple typed records can retain their qualified shallow
extent alongside existing slot age/placement; direct young objects can be
classified during their permitted scan. The owner retains the committed old
total, including old garbage until Full, instead of recounting old payloads.
No new address registry or second semantic graph is selected.
Dropping a map version or its last Rust `Arc` does not reclaim occupied OTP
words. A committed young allocation remains charged until collection resets
young occupancy; an old allocation remains charged until Full. Physical Rust
retirement and semantic occupancy are distinct even when their objects share
one original node authority.

Every producer and consumer must satisfy the following transaction contract:

- **Construct, append, build and import.** Prepare each newly owned semantic
  shell and its extent/placement with the actual physical publication. Reusing
  an existing coordinate adds nothing. A copy into another owner establishes
  destination ownership even when Rust storage is shared; source occupancy
  does not move. Failed preparation publishes neither object nor quantity.
- **Point update and sharing.** Preserve the age and extent of original shared
  keys/nodes; add only newly allocated containers, paths and entries. Scalar
  cursor changes add no shell. Binary append updates its real new-window and
  payload-credit quantities through the existing writer-purpose boundary.
- **Minor.** Retain old occupancy unchanged, count surviving young allocations
  once, transfer promoted extents to old, and remove dead young occupancy at
  commit. An old shared map subtree must stop at its original metadata before
  visiting its nodes. GC movement contributes no construction-profile charge.
- **Full, Hibernate and literal release.** The allowed complete traversal
  rebuilds exact retained stocks with original sharing. Literal copies gain
  ordinary charged ownership. New stocks and roots publish together; refusal
  retains the source stocks and graph. Vacating/reusing records changes their
  occupancy only at the same owner commit, before contained retirement.
- **Unread placement, receive and owner transfer.** Use the actual ordered
  copy/placement receipts of 3.4.1 and the original Inbox root range. Moving a
  live shell between Fragment and Heap placement transfers its stock; an old
  original remains charged until Full even after an unread copy replaces its
  reference. Whole-owner transfer carries stocks and young indices unchanged;
  close discards them only with that owner's terminal retirement.

The selected resident authority is the safe heap-owned Flat/HAMT graph,
not a new age/custody extension to the Arc Store kernel. Process space and the
mature boundary supply age; retained Old storage keeps original shared nodes
alive without per-node age atomics or an Old Arc-owner chain. Literal Areas
keep their actual immutable source and co-aged binding. Detached/table Store
ownership remains separate.

Typed allocation coordinates distinguish public values from private HAMT
heads, bitmap containers, collision tuples and leaf links. Collection skips
raw controls and preserves kinds during forwarding. Ordinary cohort transfer
uses one source-allocation memo across roots; Message copy keeps its
occurrence-expanded purpose. These selected format consumers are implemented
in the candidate. Complete their semantic accounting and lifecycle checks,
then delete the unreachable process HamtDescriptor/MapOrigin family.

Young-only Minor must stop at bounded Old coordinates before payload projection,
retain committed Old stock and inspect only roots, Young allocations and any
actually required field patches. A Fresh root may share independently matured
interiors. Retaining whole previous versions, an Old-root-only descriptor test,
a second accounting trie or a new per-node Arc-age authority does not close
that boundary. The [term scope](../crates/dreamvm-term.md) describes the selected
physical owner; the [performance plan](../plans/otp-performance-gap-closure.md)
owns the remaining semantic and collector cut.

One routing producer starts from `otp_internal_hash`, replacing current
`MapKeyHasher64` routes and sizing's separate OTP rehash together. Literal and
detached Store construction, resident builders, point probes, inline equality
and bounded lexical sessions use the same digest and stored Entry routes.
Relocation retains routes; cross-VM decoding uses destination identities.
Native and constructed map builders publish Flat maps through the pinned
small-map limit and HAMTs above it. Child routes precede parent key hashes.
Selected construction advances the existing hash stream and shared route
constructor under its work budget; synchronous construction drains the same
route constructor. Message and Fragment copy writers consume those actual
routes, and Direct point removal crossing the limit uses the existing Flat
writer. Equal map-valued keys hash alike through the same continuous typed
head, node and collision stream. Portable `phash` algorithms keep their
specified purposes.

Exact occupancy and transitions follow this runtime's actual canonical graph,
using pinned OTP node extents and GC arithmetic. OTP hashes tagged atom table
indexes, not stable name hashes: immediate `ihash_mix64(term)` and nested
`IHASH_MIX_IMMEDIATE` use the same bits. DREAM's `otp_immediate_word` matches
`(atom_index << 6) | 0x0b`. OTP explicitly declares internal hashes instance
local; external-node pointers are another local input. Follow the existing
term scope's portable-key geometry and parity register's private map-path
contract. Compare portable-key topology with OTP; check one canonical local
projection, sharing and exact transitions for local identities. Startup-table
mirroring and canonical erly identity forks are unnecessary. Literals remain
zero-charge.

Selected Flat maps own an actual keys-tuple execution word and their values.
Resident/Fragment producers create or reference the real tuple before
publication; equal key sequences alone do not establish allocation identity. Replacement
shares it; insertion/removal creates a new tuple. Tuple marking, forwarding,
copy, order/hash, ETF, detach and literal release consume this same authority.
The literal-key merge mutation retains the target map identity (3.4.5).

The selected safe representation is in the candidate. Acceptance still needs
complete source identity, resource, fault, density, bounded-work and semantic
geometry qualification. The remaining partial cold-family census cannot supply
that geometry. The cut adds no identity namespace, address registry or second
accounting graph.

Once that complete input authority exists, subtract exclusive off-heap unread
occupancy through its actual root/placement contract; Part E supplies zero
literal-area occupancy. The arithmetic transitions follow pinned OTP's
`erl_gc.c`:

- the minor or major choice: `GEN_GCS < MAX_GEN_GCS && !F_NEED_FULLSWEEP`
  (`erl_gc.c:800`);
- `minor_collection`: max-heap check including the potential old block
  (`:1399-1424`), old heap creation at `erts_next_heap_size(size_before, 1)`
  (`:1430-1446`), escalation when the mature region does not fit
  (`:1455-1457`, returns `-1` at `:1545`), new young size from stack and use
  (`:1462-1464`), shrink and grow (`:1493-1524`);
- `major_collection` (`:1824-1931`) and `adjust_after_fullsweep`
  (`:2031-2068`), including `F_HEAP_GROW`;
- `gc_cost(size_after, adjust_size)` as the collection's reduction charge
  (`:219-234`), with `adjust_size` the words moved by a shrink or grow, which
  DREAM computes from the model even though its physical move differs.

The target physical collector follows the model's decision. An admitted Minor
prepares independent new young storage regardless of the existing young
capacity. It creates old storage only when the model creates an old block;
the bound in 3.4.1 covers all later admitted promotions into that same block.
Full and Hibernate prepare a replacement graph under the same safe owner.
Physical capacity cannot force Full or a fabricated allocation refusal, and
never feeds an observable number.

`process_info` will read the model: `heap_size` is `heap_sz`; `total_heap_size`
is `heap_sz + old_heap_sz + mbuf_sz` (`erl_bif_info.c:2021-2043`);
`garbage_collection_info` is the eleven-item list of
`erts_process_gc_info` (`erl_gc.c:3619-3690`); `minor_gcs` is `gen_gcs`.
`statistics(garbage_collection)` counts completed collections as today.
Trace `gc_minor_*`/`gc_major_*` info lists read the same model.

This is the target transition, not current parity status. The `gcm` mismatch
and the max-heap row's "failed Minor falls through to a refused Full" case
remain open until complete semantic-stock producers and consumers use the
model and pinned-OTP differentials qualify it. The
[parity register](../reference/otp-parity-gaps.md) remains authoritative.

#### 3.4.7 What is deleted

The first production cut replaces today's handle-only transaction wrappers,
without adding a core allocation or future metadata. One private API moves the
existing `RegionSetOwner` wholesale:

```rust
fn with_owned<R>(
    &mut self,
    operation: impl FnOnce(Self) -> (Self, R),
) -> R;
```

Its implementation uses `mem::replace(self, Self::withdrawn())`, invokes the
operation, restores the returned owner with `*self = owner`, then returns the
result. `withdrawn()` is the private terminal `handle: None` constructor; its
Drop is a no-op. No allocation or public phase/guard type is needed. Every
success, refusal and typed failure returns the complete owner alongside its
existing result; validation/reservation before withdrawal stays before it.
Deferred collection returns the trace while restoring the source owner.
An unwind drops the moved owner through existing contained retirement and
leaves the caller's owner terminal. It cannot restore a partially edited
graph or promise rollback after panic; callers must not resume that owner.

The complete initial file fence is term `region_set/storage.rs` (literal copy,
ordinary/deferred collection), `storage/owner_import.rs` (all import outputs),
`storage/owner_fragment.rs` and `storage/owner_term_build.rs` (snapshot import
and both growth paths). Delete their temporary `Self { handle: ... }` owners
and `.owner.handle.take()` restorations together. Keep legitimate handle
publication swaps in `storage/collection.rs`, draft publication and terminal
retirement. Existing refusal/root/resource lifecycle coverage plus an unwind
case must prove owner restoration or terminal state and contained single
retirement. This is the current ownership boundary, not a precursor Box for
the later physical layout. Any remaining transaction refactor consumes the
current safe boxed core through this same boundary.

The integrated physical cut covered constructors, append/build/import writers,
lexical readers, segments, stopped relocation, root holders, collectors,
transfer, observations and retirement under `RegionSetOwner`. It replaced the
coallocated header/offset/record kernel. Major and literal-release replacement
retain their semantic transaction and rollback law on the safe buffers and
records. The remaining transaction/collector proposal must consume that
current owner rather than restore a retired physical peer.

The earlier physical conversion has removed coallocation-derived projection
and raw record machinery. Those are completed changes, not prerequisites to
implement again. Current safe storage and the remaining collector boundary
are described in the [Term scope](../crates/dreamvm-term.md).

A later young-only collector cut, after closing its remaining Old-to-Young
writers, can delete Minor-mode Old-root enumeration, the Minor branch of
`extend_implicit_old_cold_reachability`, the Old-root arms in
`B5CollectionPlan`, and redundant old-space sizing. The current physical Minor
keeps conservative Old tracing and retained Old garbage. The coallocation-
derived projection/deallocation kernel is already retired. No inactive
physical peer or unsafe writer is selected. Validate the physical owner with
property, fault, allocator, density and pinned-OTP checks; retired tagged-word
provenance proof is not current authority.

### 3.5 Part E: literal areas

Module literal areas, same-VM carriers and purge release are integrated.
Eligible persistent-map bindings already use binding-owned areas, and point
imports admit those areas. `Fun` and `NativeRecord` still make the complete
persistent binding copy-only. The remaining persistent work is full lifecycle
and accounting qualification, retirement of the legacy literal-origin
authority, and the collector cut described below. This section keeps the
semantic contract and oracle, not a proposal to build module-area plumbing
again.

#### 3.5.1 Representation

The selected `ResidentLiteralArea` retains its immutable node-format Fragment,
source publication and original root/object coordinates. Module activation
and eligible persistent bindings prepare this format once. Persistent writes
copy inherited literals into the new binding source as `copy_literals=1`
requires; reads retain that exact published source. Store remains the table or
detached control owner, not a second resident node representation.

A process Area slot retains the source. External slot-plus-offset words select
its exact public Boxed or Cons starts, including extracted subobjects at
nonzero offsets. Typed private coordinates serve HAMT containers and leaves;
they never become public roots. Source manifests retain actual binaries,
resources and callable owners. Physical addressing, exact-start metadata and
source extent checks remain owner-qualified; no global address registry or
per-object proxy is added.

An Area map's identity is its actual source/object locus. Distinct heads remain
distinct; shared interiors, leaf objects and Flat keys tuples preserve their
original aliases. Equality of payloads, arbitrary joined Stores or reconstructed
rows cannot manufacture source identity. Copy/Full/release use one transient
allocation memo across the complete cohort. Store-only detached roots keep
their own actual ownership until the destination's canonical import prepares
the selected physical graph.

Admission claims are source-qualified, move-only and deduplicated across the
complete import cohort. Keep them through real holder/mailbox publication or
private PID visibility, and through rollback on refusal. A claim acquired while
Live permits late publication after admission closes. Retirement waits for
claims to publish or withdraw before capturing targets. Co-aging a binding for
an Old-target literal-key merge must precede the field write; it is not an
extra per-descendant root inventory.

Module origin qualification uses a weak link to the exact Area to avoid a
cycle through its own stamped backing. Ordinary detach preserves that source
and locus; a fresh persistent binding strips inherited origins. A source that
cannot acquire new admission takes its purpose-correct owning copy. No shared
source or Arc count alone grants permission after closure.

Shallow collection admission checks occupancy, kind, exact start and applicable
generation before deciding whether to stop at an Old or literal boundary.
Ordinary readers retain full payload checks. Legal roots and complete rewrite
prevent stale ordinary words; arbitrary historical inert bits do not acquire
a promise of generation rejection. Reject vacant/wrong-kind slots and invalid
source offsets without mutation. Physical reserve, public root validation and
all fallible output preparation precede publication.

These producer/reader/admission mechanisms are in the candidate. Remaining
semantic accounting, Flat merge co-aging, complete release qualification and
weak-origin deletion stay open.

#### 3.5.2 Use

Literal operands and extracted children retain their actual Area source and
public object offset. Existing source qualification and import admission reuse
that binding; repeated reads do not reconstruct a Store or import a proxy for
each object. A child read remains under its qualified Area and typed allocation
view. Private HAMT links do not escape as process values.

Prepare source claims, cold-slot capacity and output custody before holder or
PID publication. Refusal leaves source, roots, ages and publication unchanged.
Requalify the actual moved binding after collection. A lexical reader never
installs a missing child slot or invents source identity from a scalar value.
The original weak module origin avoids a backedge to its own stamped Area.

#### 3.5.3 Collection and accounting

Collection retains each reached Area binding without traversing its immutable
payload. Young bindings age through the existing cold-slot index; an Old
binding stays retained without a payload walk in the later young-only consumer.
Full/Hibernate rewrite actual binding coordinates under complete roots and
retire unreferenced sources through the original contained owner.

Area bodies and literal object words contribute zero process semantic heap
occupancy. Binding metadata and backing storage retain truthful physical
allocation attribution and require density qualification. Same-source object
identity survives admission and moving collection. Flat merge's Old-target
literal-key graft must co-age the complete binding before publishing its field;
that producer remains unfinished.

The remaining producer/carrier/release cut must delete weak
`B5Header::literal_origins`, `ResidentLiteralOrigin` and whole-origin rewrite
paths after every consumer uses Area bindings or purpose-correct copied
storage. Module and eligible persistent-map Areas already exist. Their focused
controls do not establish the full lifecycle/accounting or young-only result.

#### 3.5.4 Carriers

Literal sharing follows OTP site by site:

| Carrier | OTP | Current DREAM behavior |
| --- | --- | --- |
| Local message and alias message | shares (`erl_message.c:771`, `erl_proc_sig_queue.c:2171`) | Canonical Fragment transport retains qualified Area provenance; destination publication admits or reuses the source binding |
| Rustler `enif_send` | shares (`erl_nif.c:971`) | The current shim document does not retain an Area locus; qualify its literal identity and heap-size behavior independently (section 6) |
| Same-owner direct copy (S3) | shares | the copy maps the source cohort to the receiver's cohort, retaining each original coordinate |
| Spawn arguments | shares (`erl_process.c:12546-12638`) | literal entries in the pending intent's Fragment |
| ETS insert | copies (`db_store_term`, `erl_db_util.c:3559-3600`) | copies |
| `persistent_term:put` | copies into its own literal area | Eligible map bindings use their own area; a `Fun` or `NativeRecord` keeps the complete binding on the copied path (3.5.7) |
| Distribution and `term_to_binary` | portable encoding | Encode values without exporting process or Area addresses |
| Ordinary `OwnedTerm` egress and Rust host replies | detached ownership | Preserve qualified provenance; destination import admits the Area while permitted or performs the purpose-correct copy |
| Timers' stored messages | detached timer payload | The timer owner retains its immutable OwnedTerm; actual arm/delivery purpose and destination admission govern copying |

A carrier retains the actual qualified Area source and original public object
locus. It never treats sender slots or equal Store contents as destination
authority. Imports use the existing exact-source cohort transaction, preserving
aliases across roles; per-field reconstruction would lose that identity.

A carried process map uses the canonical node-format Fragment, preserving
actual shared heads, interiors and Flat keys tuples across its root cohort.
Qualified literal edges retain their exact Area source and original public
object locus. Destination admission maps those sources to its own Area slots;
ordinary copied nodes use destination process coordinates. Source-free carrier
publication never retains sender words or a private per-edge proxy.

A source-qualified claim acquired while the Area is Live permits its holder
publication after admission closes. Retain that claim through the actual
receiver append or private PID visibility, then release it. Retirement waits
for earlier claims to publish or withdraw before capturing targets. New or
unclaimed admissions after closure use the purpose-correct copy, as described
by the [persistent-term release contract](../crates/dreamvm-persistent-term.md#global-value-lifetime).

#### 3.5.5 Holders

The complete set of places a literal edge can live (D4): process heaps and
every root category G4 lists; same-VM carriers in a receiver's ingress or
lane; pending spawn intents. Detached owners can retain qualified provenance,
but cannot admit new Area references after closure without an existing claim.
Release must cover every admitted holder; retained physical backing alone does
not grant future borrowing.

#### 3.5.6 Release on purge

Purge already decides, through the `check_process_code` orchestrator, that an
old generation goes away. Its literal area then releases as OTP's collector
does (`beam_bif_load.c:1465-1520`), driven by the orchestrator instead of an
Erlang collector process:

1. The area's admission closes. Earlier claims may finish publication or
   withdraw; retirement waits for them before capturing targets. Carriers
   without a qualifying held claim copy instead (3.5.4).
2. Every process receives a copy-literals system task, iterated over all
   processes as OTP's `erlang:processes_iterator` does. A process that holds
   no cohort for the area answers at once.
3. A holder runs OTP's literal GC: an ordinary major collection, then a copy
   of every literal object of the area still reachable into its heap with one
   forwarding table keyed by the canonical original source and locus, so
   sharing across all of its source seats is preserved
   (`erts_garbage_collect_literals`, `erl_gc.c:1104-1200`), then drops the
   complete cohort. The replacement collector and carrier copier use the original
   Fragment/Store source projections; no per-edge wrapper or second importer
   may change the identity key. Arrivals already folded are heap words and
   are covered; arrivals still staged copy their literal objects into their
   own Fragment, as `handle_cla`
   copies into the message's fragment (`erl_proc_sig_queue.c:8185-8263`).
4. A fenced process saves the task until its fence lifts (F3). An exiting
   process answers after its heap is gone.
5. After every captured target completes, the orchestrator drops its release
   custody. Detached sources may retain backing, but cannot reopen admission.
   Final Area destruction follows the original contained retirement path.

`code:purge/1` returns once the release is queued, as OTP's does; the copying
is asynchronous in both. `erts_internal:wait_release_literal_area_switch/1`
keeps returning `ok` because DREAM has no Erlang collector process waiting on
it; the parity register records that DREAM does not run
`erts_literal_area_collector`, which was already true.

#### 3.5.7 Persistent terms

Eligible persistent-map bindings already have binding-owned literal areas.
Their shared-size preparation counts original shared objects and Store/HAMT
allocations, and point imports can admit the area's source slots. If a binding
contains a `Fun` or `NativeRecord`, the current eligibility check selects the
copied path for the entire binding; it does not publish a partially borrowed
area. This is per-binding eligibility, not a claim that all persistent-term
families use literal areas.

The remaining contract is to qualify the complete persistent-term producer,
replacement and erase lifecycle, same-VM carriers and release ordering, and
heap-stock accounting against the original binding and its shared map graph.
Keep point lookup and snapshot value roles on the binding's area root; copied
keys and result containers keep copy purpose. Store-only nested maps retain
their Store root identity, physical maps retain their original locus, and
module-qualified aliases use the verified inverse lineage in 3.5.1. Do not use
a generic Store cache or backing equality as evidence for
`erts_debug:same/2`.

Before deleting weak resident literal origins, every producer, carrier,
release path and accounting owner must use the qualified area slots or the
ordinary copied path. Preserve alias, release and accounting differentials for
both eligible and copy-only bindings. The eligibility check and shared-size
census alone do not qualify the complete lifecycle or establish readiness for
young-only Minor.

## 4. Types

Use the existing owners: RegionSetOwner for process storage and typed map
allocations, ResidentLiteralArea for immutable literal backing, ProcessHeap
for collection policy and the interpreter's concrete purpose holders for
resumable work. Scheduler inventory joins their actual roots. The selected
codec movement fence qualifies its exact heap and continuation until raw reads
end, then ordinary result installation may collect.

Keep active scratch with its real operation and preadmit it fallibly. Extend current types where a remaining consumer needs state, preserving one
owner for each boundary.

## 5. Failure modes

| Event | Under S5 |
| --- | --- |
| GC request while a codec is trapped | Saved, run when the fence lifts, reply sent after the collection, as OTP's delayed GC tasks. |
| Heap pressure while fenced | No collection. Encode allocates nothing in the heap; decode and `binary_to_list` claimed their words before fencing; split reserves after its search, unfenced. |
| Kill or exit mid-codec | The actual heap and holder explicitly cancel the claim after raw reads and frames retire. Owning continuation sources enter postlease retirement. Cleanup may then move the heap; a token destructor has no such authority. |
| Owner transfer while fenced | The heap handle moves without copying; the fence and the continuation's words stay valid. |
| Message to a fenced receiver | Stays staged or on the lane. S3 direct application refuses by the new conjunct. |
| Hot purge while a process holds literals | Release epoch set; copy-literals tasks; holders copy before dropping their cohort; fenced holders defer; staged carriers copy into their own Fragment. A holder the purge misses keeps the area alive through its `Arc`. |
| Purge while a fenced continuation holds literal words | The process's copy task is saved until the fence lifts, so the continuation never sees its words rewritten. |
| `max_heap_size` | Checked by the geometry model at every collection exactly where OTP checks (`erl_gc.c:1399-1424`, `:1858-1872`, `:1166-1180` for literal GC). Not checked at a decode claim, as OTP does not check at `HAlloc`. Literals never count. |
| `fullsweep_after` | `gen_gcs` against `max_gen_gcs`; `fullsweep_after = 0` makes every collection major, so preserving Minor never runs. |
| Old section too small for the mature region | The model escalates to major, as OTP returns `-1`. |
| Young-buffer or workspace reservation fails | The original owner and roots remain unchanged; report the actual allocation refusal through the existing terminal path. Do not relabel layout shortage as OTP Full escalation. |
| Panic inside the preserving commit | An invariant failure. Panic containment leaves one terminal owner; no partially committed owner is reused. |
| Relation stack growth fails | `system_limit` for that call; no state to unwind. |
| Malformed storage in a relation | `RelationRejection::Malformed`, raised as today's storage rejection. A cycle (R4 violated) is caught by a debug assertion; in release it is the same class of invariant failure as any corrupted interior. |
| Deep or exponential relation | Runs to completion without yielding, as OTP's `eq()`. Latency equals OTP's. |
| Trace or debugger during a fenced continuation | Serve ordered control effects and immutable observations without target-heap imports or builds. Retain any message output in its owned/deferred arrival carrier; do not block codec progress behind that output. |
| Hibernate | Not reachable inside a BIF continuation. |

## 6. Interop

Per the [interop compatibility analysis](structural-change-interop-compatibility.md),
section S5:

- **Native hosts and same-pid Rust processes: adapt.** A host's heap is a
  process heap: relations, fences and literal slots apply unchanged. The
  preserving minor roots everything the replacement collector roots, including
  Rust parent records, the native mailbox detach session's partial owners and
  S4's in-slot native frame records (G4). Host sends and replies use the S3
  host send path; when it copies a literal-bearing term into a same-owner BEAM
  receiver, it maps literal slots as the dispatcher's direct copy does.
- **Borrow law: unchanged.** `TermRef<'view>` relations are kernel calls on
  the borrowed segment and return plain values; no view enters a future or a
  continuation. Fenced continuations hold inert words, never views.
- **Fibers: unchanged.** No fiber runs a BIF continuation; a fiber that
  applies BEAM parks first. Fiber bootstrap scopes take the scheduler lease as
  S2 already requires.
- **Typed mailboxes: adapt.** `ctx.recv::<T>()` decodes through the native
  detach session, which preserves qualified literal provenance in its owned
  result. Typed decoding retains those canonical owners. Direct discovery and
  final copy/sealing still need the session budget completion described in the
  [GC scope](../crates/dreamvm-gc.md).
- **Embedding API and SDK: unchanged contract.** Ordinary `OwnedTerm`
  detachment retains qualified source provenance. Destination import admits
  the original Area while allowed, otherwise it makes the purpose-correct
  owning copy. Persistent writes select `copy_literals=1` separately.
  `TermRef::exact_equal_bounded` disappears from the hidden BIF-author surface;
  the surface inventory is regenerated.
- **`rust/2` doubles and virtual time: unchanged.** No BIF table or clock
  change. Helper ordinal 10 is resolved per VM like every S4 helper.
- **`dreamvm:spawn_native`: unchanged.** Native spawn arguments use the same
  qualified detach and typed-decode owners. Rust field lifetime cannot reopen
  retired Area admission.
- **Rustler NIF shim: adapt.** `Env::send` of an argument term that contains a
  literal copies it today and keeps copying; OTP shares it, so a receiver's
  heap size can differ. The shim uses a semantic NifCallTermDocument without
  an Area-locus carrier; qualify this boundary with a pinned differential before
  claiming literal-identity or heap-size parity. It does not inherit ordinary
  OwnedTerm provenance merely because its input came from BEAM.
- **Distribution: unchanged.** The router encodes detached values through
  `dreamvm_etf`, not the BIF continuation, and literal words never cross a
  node.

## 7. ADR effect

[ADR 0063](../decisions/0063-bounded-data-operations.md) records:

- **ADR 0041, amended.** Relations do not yield. A fenced continuation may
  retain execution words, without root admission, while its owner holds that
  continuation's movement fence; they are projected as children of the fenced
  owner. The `execution-word-v1` external class also names objects in an
  immutable literal area through a `ResidentLiteralArea` source slot. The
  "Suspension and completion ownership" sentence that a continuation retains
  only scalar state and `YieldingRootId`s is narrowed to unfenced
  continuations.
- **ADR 0049, amended.** The safe independent-buffer owner is integrated;
  Part D no longer needs to replace the retired raw coallocation. Full and
  Hibernate replacement collection and weak literal origins remain.
  Part E deletes those origins before a later young-only Minor. Complete
  constructor, reader, writer, collector and retirement cutover replaces the
  selected physical authority without a selector or new unsafe grant. Full and
  Hibernate retain their complete-root replacement and rollback contract.
  Literal areas remain a narrowed immutable attachment; slice 5c stays closed
  for general mailbox attachment and public values. Fresh density and
  lifecycle proof qualify the actual replacement.
- **ADR 0058, clarified.** Independent buffers remove the former coallocation
  constraint. Physical Old-preserving Minor is an intermediate cut with
  conservative Old tracing; a later young-only Minor still needs its complete
  traversal, edge, accounting, capacity and retirement rules. No unsafe
  permission is extended.
- **ADR 0060, related.** The kernel is a segment client and adds no segment
  API beyond the collector's existing accessors.
- **ADR 0061, amended.** A fenced receiver uses detached arrival ownership
  for both direct publication and its heap-copy fallback. Same-owner direct
  copy maps literal slots.
- **ADR 0062, related.** Helper ordinal 10 is appended; the collector walks
  native frame records through S4's root inventory API.

The reduction factors are a parity fix owned by the reduction lane, not an ADR
change.

## 8. Test plan

Each item says what a defect would look like.

### 8.1 Counter laws (test-observability, real fixtures)

Laws in `crates/dreamvm-sched/tests/bounded_data_laws.rs` on the ETF row
fixture, the data deep-dive probes (`ddp`, `gco`, `gcm`, `gcl`, `gcf`, `ddw`),
a split and matches fixture, a length fixture and the literal-operand probe.
Landed first at today's values, tightened per commit:

- relation: zero yielding slices, zero root admissions, zero seen-set
  insertions and zero reductions per compound relation; zero native exits per
  compound relation once ordinal 10 lands;
- codec: zero root-slab entries per encoded or decoded value beyond the
  admitted arguments; zero collections, growths and heap imports while fenced;
  one claim per `binary_to_term`; one reservation per split result;
- prefix: zero continuations and zero slot exits for inputs within the budget;
- minor: zero old object words or cold payload children visited; shallow
  start and slot-metadata checks bounded by roots and reached young fields;
  zero complete B5 openings or typed-payload validation in admission;
  copied words equal to the live young physical extent; zero old-storage
  replacement allocations when old capacity suffices (young storage still
  changes);
- literal: zero heap words copied per literal operand use; zero literal-area
  payload words traced; one complete source-slot cohort per (process, area),
  reused after hint eviction and promotion.

A missing fence check shows as a nonzero collection count inside a fenced
continuation; a missed old-scan deletion shows as old words visited.

### 8.2 Differentials (ADR 0008, pinned OTP 29.0.5)

New fixtures under `crates/dreamvm-test-fixtures/sources/`, compiled with the
pinned `erlc`, committed with `git add -f`:

1. **Heap geometry.** Scripted allocation, `garbage_collect/1,2` with
   `{type, minor}` and `{type, major}`, `spawn_opt` with `min_heap_size`,
   `fullsweep_after` 0, 1, 10 and default, and a retained old term
   (`gcm`, `gco` shapes). Compare `heap_size`, `total_heap_size`,
   `garbage_collection`, `garbage_collection_info` (all eleven items),
   `statistics(garbage_collection)` deltas and `process_info(reductions)`
   after every step. A wrong shrink rule shows as a `heap_size` mismatch after
   the first minor.
2. **GC cadence.** Allocation loops of fixed shape without explicit GC;
   compare collection counts and `minor_gcs` at the end. Cadence follows the
   geometry, so a wrong `heap_sz` shows here first.
3. **Max heap.** The parity register's controls, plus the open "failed Minor
   then refused Full" case, which must now agree.
4. **Relations.** `=:=`, `==`, `<`, `compare` style sorting with `lists:sort/1`
   over lists, tuples, bignums, floats including `-0.0`, refs, pids, ports,
   funs, binaries including unaligned sub-binaries, flat and HAMT maps of
   equal and unequal size, and mixed flat and HAMT maps of 33 to 70 entries;
   compare results and `process_info(reductions)` deltas. A charged relation
   shows as a reduction delta.
5. **Codecs.** The ETF row and the per-shape table of
   `dream_etf_reductions_diff`, plus GC counts across a large encode and decode
   (`ddw`); `garbage_collect(Pid)` sent to a process inside a large
   `term_to_binary`, with the reply ordered after the BIF's return.
6. **Literals.** `gcl`, `gcf`: `total_heap_size` with a held 20,000-entry
   literal equals OTP's; `erts_debug:same/2` on repeated fetches (the
   `map_ops_test` fixture) and after a collection; a literal sent to another
   process leaves the receiver's `heap_size` equal to OTP's; `code:purge/1`
   with a live holder, then the holder's value is unchanged, its internal
   sharing is preserved (`erts_debug:same/2` between two paths into the copied
   value) and its heap grew as OTP's does.
7. **Prefixes.** `length/1`, `lists:member/2`, `lists:reverse/2`,
   `lists:keyfind/3`, `++`, `--`, `binary:split/3`, `iolist_size/1` at lengths
   on both sides of the inline bound from a process with a known remaining
   budget; compare results, reductions and `context_switches`.

### 8.3 Property tests

- **Relation kernel.** `proptest` graphs with sharing, every family, both map
  representations and literal-area words, compared against a test-only
  reference that detaches both operands and compares the detached values with
  the existing Store semantics. Also: `relate(a, b, Exact)` agrees with
  `key_hash` equality on equal keys.
- **Literal coordinates.** Construct valid multi-segment and manifest-joined
  Fragment sources through production constructors, including retained joins
  outside one selected semantic root; check the full typed
  coordinate limits without the test-only compact representation. Distinct
  scalar starts with equal values or shared binary payload remain distinct
  words. Public and nested module HAMT aliases, Store-only roots and general
  physical map roots retain their original coordinate selections through
  Minor, Full, hint eviction, message/spawn import and release. Shared map
  fields and external roots use one cohort, including earlier, same and later
  source placements. A full-source `term_to_iovec` binary retains its original
  word. A failed block admission publishes no prefix; keeping one source seat
  retains every sibling required by a later cross-source child.
- **Fence model.** Random interleavings of fenced slices with deliveries, GC
  requests, purge requests, exits and owner transfer. After every step: the
  allocation base and descriptor are unchanged while fenced; every deferred
  request is answered after the fence lifts, in order; no message is lost or
  reordered.

### 8.4 Collection model and fresh-copy oracle

Exact semantic geometry must cover every family in 3.4.6, shared/unshared Flat
keys, branching HAMT versions across collection generations, cross-owner map
copies and partially dead versions. Compare actual occupancy after each
transition; cumulative construction words are not the oracle. The complete
map producer/consumer cut is required for these laws.

Map cases retain a literal base and changed versions sharing off-path nodes,
including full-hash collisions with old rope branches. Preserve distinct
physical map heads backed by one joined Store, shared original interiors and
exact key/value loci; reject an equal Store as physical-source evidence. Copy,
send, import, nested-map lookup and release must preserve those selections
without flattening untouched literal subtrees or retaining sender coordinates.
Exercise raw-map topology preparation at original put, including maps used as
keys through tuples/lists and composed Fragments. Compare portable-key node
geometry and actual map-valued-key hash traversal with pinned OTP. For atoms
and other instance-local identities, assert one canonical local digest across
all producers and exact local occupancy/transitions rather than mirroring
another VM's startup table. Literal source nodes always contribute zero.

A model over one `ProcessHeap` interleaves construction, every mutation point
of 3.4.5, imports, literal uses and forced minor, major and hibernate
collections. After every collection a test-only oracle detaches every root,
and the model asserts structural equality and internal identity (equal words
for shared subgraphs) against the pre-collection detachment, the hash of old
words and old start bytes is unchanged by every minor, and every young
slot satisfies 3.4.3. Retain a real old-to-old graph while forcing young
growth, post-peak shrink and repeated Minor with the same nonempty old block.
Assert unchanged old allocations and zero old object-word and cold-child
visits across preparation, commit and accounting. Count shallow start and
slot-metadata checks separately, bounded by roots and young fields. Separately
count Young-index reclamation and contained Young retirement. Keep shared
interiors independently of their former root: let R0 survive, publish Fresh R1
sharing interiors, remove R0, mature the interiors, then remove R1's last edge.
Minor must retain occupied Old storage without reading or recursively retiring
those allocations. After Major, release a literal map beneath a Survivor parent
into Old, remove that parent and run Minor. Verify the same law across Full,
Hibernate, owner transfer, literal release and exit. Refuse destination
preparation and contain destructor panic; roots, ages, source custody and
publication stay unchanged. Release acknowledges only after actual source/heap
completion. No new Old Arc-owner chain is part of the selected implementation.
Reject interior, vacant and wrong-kind old roots without mutation. Reject mismatched
expected generations on binary-window and overlay coordinates that actually
carry them; ordinary external root words carry no generation. Include
off-heap unread growth, shared roots, both queue-mode transitions and receive
after repeated collections. A missed old-to-young edge shows as
a dangling or changed root after a minor. The oracle is test scaffolding and
never compiles into the runtime.

### 8.5 Fault injection

Allocation failure at the relation stack, the minor young buffers and queue, the
decode claim, the literal slot install and every release copy; panic inside a
relation, inside the minor commit and inside a fenced slice; kill at every
slice of encode, decode and split; exit while a GC request is deferred. Assert
the typed terminal, an unchanged or terminal owner, no published claim and no
lost reply.

### 8.6 Miri

Existing tagged-word operations with pointers derived from each independent
live buffer, young replacement while old-to-old words remain live, safe old
tail initialization, cold-vector growth between loans, slot vacancy and reuse,
the `ResidentLiteralArea` source cohort with its `Arc`, rejection of a word
naming a vacant slot, and generation-bearing leases rejected after reuse.
Complete-root rewriting must leave no legal ordinary word naming the retired
object; no generation rejection is asserted for inert historical bits alone.
Miri must report no undefined behavior. This is representation and integration
evidence, not permission for a new raw collector writer.

### 8.7 Interop

The stage checks of the compatibility analysis, plus: a native host receiving
a literal-bearing message and decoding it; a fiber task whose bootstrap
arguments contain a literal; typed `call` and `reply` with literal payloads
across schedulers; `Node::with_process` returning a literal; the Rustler
stock-NIF differential.

## 9. Current boundary and remaining work

The [performance plan](../plans/otp-performance-gap-closure.md) owns current
sequencing and integration. This design retains the semantic contracts and
oracles; the dated commit sequence and file fence have been removed.

Integrated cuts include synchronous relations, fenced ETF encoding, safe
independent RegionSet buffers, physical Old-preserving Minor, module literal
areas with same-VM carriers and purge release, and eligible persistent-map
binding areas with point-import admission. A `Fun` or `NativeRecord` keeps its
whole persistent binding on the copy path.

Remaining outcomes are:

- Complete canonical map topology and hashing against pinned OTP, including
  shared map and cold-family semantic stock across constructors, imports,
  updates, collection and retirement. The current selected-family census does
  not establish complete geometry or sharing-aware HAMT stock.
- Replace physical direct-survivor words as the GC reduction input with the
  selected semantic OTP quantities, including the collection-specific resize
  term. Preserve the separate hibernate charge and pinned-OTP reduction
  oracle.
- Complete persistent-value replacement, erase, carrier, release and
  accounting ownership for area-eligible bindings and the whole-binding copy
  path. Keep source identity and sharing through point imports and snapshots.
- Retire `literal_origins`, `ResidentLiteralOrigin` and their rewrite paths only
  after every remaining producer and release consumer uses area slots or
  ordinary copied storage. Eligibility and area census alone are not a complete
  lifecycle proof.
- Bring Direct detachment's graph walk, copy and final allocation preparation
  under its charged session; preserve source refresh, refusal custody and
  charges through success and failure.
- Cut Minor traversal over to young-only only after every Old-to-Young writer,
  literal-release edge, binary-vheap escalation rule, unread suffix and queue
  conversion is covered. Preserve Old roots through current legal writers, then
  require zero Old object-word and cold-child visits, bounded shallow checks,
  property and fault coverage, Miri, and pinned-OTP differentials.

The old MapOrigin regression manually aged a legacy record and does not prove
a production Old-to-Young edge. Remove unreachable cold-map paths and audit
actual direct-field, NativeRecord, Fun and MatchContext graft producers before
choosing a narrow barrier. Do not infer young-only completion from preserved
Old buffers, current root-range queries or partial committed stocks.

## 10. Expected gain

Committed stocks remove ordinary observation walks; preserving Old storage
and limiting tracing to eligible young data target different collection costs.
Relations, codecs, literal sharing and bounded copy each need their own actual
consumer measurement. Reuse ETF, parser, literal-release and retained-map rigs,
checking sharing, output, original reduction semantics and memory separately.

A literal-copy reduction is not a density result until live, active and
post-peak populations are measured. Keep binary backing credit, shared map
nodes, occupied Old garbage and failure scratch truthful across collection
and release. Neither a smaller type nor summed per-phase estimates establish
whole-runtime recovery. Compare the current integrated release with the
coherent original pre-C1/C3 basket on its recorded inputs and metrics.

## Not pursued

- **Keeping a work bound as a latency policy.** OTP's relations have none, and
  a bound forces either a second resumable engine or a semantic divergence.
  Latency equals OTP's.
- **A seen-set memo for DAG-shaped compares.** OTP has none; word identity
  covers sharing within a heap. A memo costs every compare to speed a case OTP
  does not speed.
- **Rooting codec frames more cheaply.** The protocol, not the root slab's
  constant, is the cost; OTP's answer is the fence.
- **Retaining coallocation with finite young headroom.** Young growth changes
  the old section's offset even if the base address stays fixed. Reordering
  sections only postpones that limit. Neither preserves old addresses for
  every Minor admitted by OTP's independently sized young and old blocks.
- **Sliding compaction of the young section in place.** Three passes over the
  young region and a forwarding table, against one Cheney pass and a reusable
  scratch the size of OTP's new young heap.
- **Promoting every young survivor.** It would drop OTP's high-water aging and
  change `garbage_collection_info` and GC cadence.
- **A VM-global literal word space.** Context-free literal words would make
  carriers trivial but need a VM-wide registry read on every projection and
  let a holder that release missed read a reused area. Per-process slots keep
  qualification owner-local and make a missed holder a memory cost, not a
  stale read.
- **An Erlang `erts_literal_area_collector` process.** DREAM's purge already
  runs a per-process orchestrator; a second release driver would be a second
  authority. Starting the OTP process for `erlang:processes()` parity is a
  separate parity item.
- **Map construction and update settlement.** Not a relation. The kernel is
  available to it; its design needs its own measured consumer and owner.
- **Converting `maps:merge`, `phash2`, persistent-term operations beyond the
  binding-owned map-area path, and ETS traps now.** They are fenced in OTP and
  can use this protocol, but no attributed row needs them; each converts with
  its own consumer.
