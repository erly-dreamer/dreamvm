# 0063: Bound data operations the OTP way

Status: Proposed
Date: 2026-10-19

Amends: ADR 0041 (relations do not yield; fenced continuations may retain
execution words; external words name literal-area objects), ADR 0049 (the
literal-origin vector is deleted; independent owned storage replaces
coallocation for preserving Minor; literal areas are a narrowed immutable
attachment) and ADR 0061 (the
quiet-receiver predicate excludes fenced heaps; same-owner direct copy maps
literal slots). Clarifies: ADR 0058 (the physical requirements of preserving
old storage).
Production replacement follows ADRs 0048 and 0051.

Relates to: ADR 0008 (differential testing), ADR 0009 and 0013 (unsafe
posture), ADR 0060 (slot-scoped storage), ADR 0062 (native helpers and frame
records), and the [S5 design](../design/s5-bounded-data-operations.md).

## Context

On the 2026-10-18 attribution the ETF row costs 15.3 times its historical
instructions, 93 percent of the gap in rooted yielding data engines and the
replacement collector:

- Compound `=:=` past a 4,096-value inline bound runs a yielding engine that
  re-admits every child as a root and memoizes in SipHash seen-sets: about
  13.9k instructions per value against about 65 historically, and about 57K
  reductions for an 8,000-element compare where OTP charges none. Every
  ordering BIF yields unconditionally.
- `term_to_binary` and `binary_to_term` root every intermediate through the
  yielding root slab and allow collection between slices. OTP disables
  collection while they are trapped and holds raw terms in its trap state.
- A B5 minor collection replaces the whole allocation, enumerates every old
  object as a root and copies old storage: 650 to 1,100 instructions per live
  word against 84 to 125. Its heap-size arithmetic only grows, so
  `process_info` heap fields differ from OTP after minor collections.
- A module literal is copied into each process that uses it. A 20,000-entry
  literal adds 514,604 words to `total_heap_size` and 128M instructions to
  every full collection; OTP keeps literals outside the heap and skips them.
- `length/1` and the other list and binary scans always yield, even on short
  inputs.

Reductions over-charged by yielding BIFs are fixed generically by a separate
lane. This decision keeps OTP's reductions and changes what the engines are.

## Decision

### Implemented relation consumer scope

The current cut covers `=:=`, `=/=`, `==`, `/=`, `is_eq_exact`,
`is_ne_exact`, `is_eq`, and `is_ne`, including existing generated exact-guard
callers. It uses one private synchronous equality kernel under the existing
immutable source loan. Call-local fallible remainder frames replace bounded
equality attempts and their yielding fallbacks. No scheduler scratch interface or native stack change
is a prerequisite. Stack allocation refusal is typed and reaches
`system_limit` at a BIF boundary.

Flat and prepared Fragment maps use their existing canonical key/value
arrays. HAMT and Hybrid maps borrow physical entries, reuse stored hashes,
and probe the other overlay then its base. Mixed forms hash each array key
once using the existing internal semantic hash law. Nested map keys and
collision retry stay in explicit traversal frames. Every borrowed Fragment
child keeps its actual root and publication plan so canonical schedules are
qualified by the root's physical identity rather than reconstructed.

Equality comparisons charge only the existing instruction or call entry. OTP
29.0.5 `erts/emulator/beam/bif.tab:299` selects `seq_2` for `=:=`;
`erl_bif_op.c` calls `eq()` from `seq_2` and `sneq_2`. `seqeq_2` and `CMP_EQ`
are the equivalent-equality precedent. `CMP_EQ_ONLY` selects
`erts_cmp(..., 0, 1)` in `erl_utils.h`. `utils.c` compares map keys in exact
mode and restores loose mode for values, including HAMT values. Pending
pairs and remainder frames retain that mode explicitly; a map used as a key
keeps exact mode for its whole graph. Scalars reuse the existing precise
integer/float significand and exponent comparison.

The order cut covers `<`, `>`, `=<`, `>=`, `min`, `max`,
`erts_internal:cmp_term`, `is_lt`, and `is_ge` at their existing direct,
external-call, apply, and interpreter guard boundaries. A separate private
order loop reuses the equality kernel's borrowed source reader and uses one
call-local fallible stack. Arithmetic order uses precise numeric comparison;
exact key order distinguishes numeric types. Compound map keys retain exact
mode through their entire graph. Maps compare size, then all keys in exact
order, then values at the least differing key. Canonical indexed pairs
compare directly. Store and Hybrid maps collect borrowed coordinates once
and merge-sort them, with nested key comparisons on the same explicit stack.
Wide resident Flat maps borrow physical child words once and normalize only
the atom run with that stack; other key families already have canonical
order. No child root, source owner, or publication plan is cloned.

OTP 29.0.5 `erl_utils.h` selects `erts_cmp(..., 0, 0)` for arithmetic
order and `erts_cmp(..., 1, 0)` for `CMP_TERM`. `utils.c` switches map keys
to exact mode and restores the outer value mode. Its native-record path uses
`field_order` to restore definition order, as specified by `erl_record.h`.
`erl_bif_guard.c::min_2` and `max_2` keep the first argument on arithmetic
ties. The documented `cmp_term` atom-intern-history exception remains:
DREAM's canonical map comparator follows comparison-operator key order;
this cut does not claim OTP's exact FlatMap shortcut on those inputs.

ETF encoding also has a production raw-frame consumer joined to the original
heap/holder movement fence and actual-budget accounting. Its implementation
lives in `dreamvm-bif-erlang/src/term_to_binary.rs`, interpreter resident
yielding custody and the GC heap fence. The safe independent-buffer physical
owner is integrated while retaining replacement collection.

Runtime map-query hash, other map/list continuation consumers, decode,
remaining short scans, literal areas, complete heap geometry and preserving
Minor remain proposed. Existing encode and relation consumers do not qualify
those boundaries. This decision remains Proposed until its broader scope is
qualified.

### Relations decide in one pass

Exact and equivalent equality, arithmetic and total term order, `min`, `max`
and the internal map-key hash run as one non-yielding kernel over raw
execution words under the slot's storage segment, with an explicit stack lent
from the per-scheduler effect workspace. The kernel follows OTP's `eq()` and
`erts_cmp_compound()`: word identity short-circuits shared subgraphs, there is
no work bound, no root admission and no seen-set, and it charges no reductions
beyond the instruction or BIF call itself. Map fields compare in each
representation's canonical order; a flat map and a HAMT map of equal size, a
pair OTP never meets, compare by keyed lookup. Stack exhaustion raises
`system_limit` for that call.

The bounded inline kernel, the comparison continuation, the relation purposes
of the lexical semantic workspace and the resumable semantic pair are deleted.
Generated code reaches the kernel through one appended helper.

### Continuations that OTP fences run fenced

A yielding BIF runs with its owner's heap fenced exactly when its OTP
counterpart calls `erts_set_gc_state(p, 0)` before trapping: the
`term_to_binary` and `binary_to_term` families, binary search and split,
`binary_to_list`, the iolist family, `++` and `--`. Other traps keep rooted
state, as their OTP counterparts keep term arguments.

The first complete consumer is `term_to_binary/1,2` and
`term_to_iovec/1,2`, together with their real movement, signal and retirement
boundaries. A fence without that production cut is not an intermediate
runtime authority. Other codecs below retain their existing protocol until
their own consumer changes.

Seeds retain argument root IDs, not raw words. The first qualified resume
walks under the actual heap's immutable loan and receives the current call's
remaining reduction budget. Only if it retains raw frames across suspension
does the exact heap and holder arm the fence before relinquishing their
exclusive borrow. Zero-work setup is not a trap. A first-slice completion
remains unfenced.

A real size/encoding-work trap exhausts that invocation's actual remaining
`fcalls`, matching OTP's `RETURN_STATE` and `BUMP_ALL_REDS(p)`
(`external.c:2466-2474`). General completion instead charges actual
`(initial_reds - reds) / TERM_TO_BINARY_LOOP_FACTOR` work; preserve the
small-simple fast path's explicit one-reduction debit. Setup transitions and
host-buffer chunks are not semantic traps. Retention or restoration after a
paid trap preserves its progress and paid receipt. Output-install retries
retain owned output and the settled charge, without re-encoding or billing
the invocation's whole budget again. The existing resume/result states and
accounting owner carry this distinction, not a new protocol variant.

Ordinary ETF maps preserve flat key-array order and reverse physical HAMT
order. Disjoint Store and resident overlay providers merge by original route
hashes, with exact key comparison only for a collision. Activated Fragment
HAMTs use the original published Store, not a canonical semantic schedule.
Only `deterministic` sorts pairs; its non-simple flat-map work is charged by
the same real-context sort engine. Ordinary HAMT representation depends on
runtime-local routing bits, so deterministic bytes are the cross-runtime
representation control. Ordinary proofs cover actual BEAM roundtrip equality,
wire geometry and the independent original-provider traversal law.

Map sorting preserves pinned OTP's quicksort branch, cutoff and work traps.
OTP includes allocation/comparator addresses in its pivot seed and adds
scheduler randomness above 128 entries. Its reduction total is therefore
runtime dependent, even for repeated equal inputs. DREAM uses the actual
private temporary allocation/comparator address material through OTP's hash
for the extra seed above that threshold; smaller inputs use one. This needs
no new random generator, VM state or public counter. Addresses supply entropy
only and confer no access authority. Preserve the seed and partial sorting
progress across yields. Exact stable-case assertions remain; randomized
sort evidence checks semantic bytes and actual selected work/trap rules,
without asserting a fixed cross-VM reduction total.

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

The heap policy owns exclusion. The existing resident yielding holder keeps
its claim, including while its body is taken out. Reuse the holder's
nonwrapping generation and qualify the exact weak heap publication; serial
equality alone can join a foreign process. Each resume and whole-owner
transfer restore checks that same join under the canonical lease. There is
no second heap owner, shared readiness flag or token destructor that reaches
back into the separately owned heap.

While the fence is set:

- every mover refuses: collection, growth, moving installs and imports, and
  tail appends by anyone but the continuation;
- collection requests, purge scans and literal-copy requests are saved and
  run when the fence lifts, in order, before the next instruction;
- both same-owner direct delivery and its heap-copy fallback decline in
  favor of detached arrival ownership;
- signal service applies ordered control effects, retaining converted DOWN,
  CHANGE and trapped EXIT messages in owned or deferred arrival carriers
  without target-heap construction; existing builders and introspection must
  not bypass that boundary;
- queued messages and deferred system tasks do not block resumption of the
  codec needed to lift their fence;
- completion, cancellation, error and exit release the claim explicitly
  through the actual heap and holder, after retiring raw frames and reads,
  before exception construction or cleanup that may move the heap. Owning
  continuation sources retire outside resident and heap guards.

A fenced continuation's frames hold inert execution words and integer
cursors. Only its BIF arguments are admitted as roots during the fenced walk.
Each slice opens one qualified immutable owner reader and retains no Rust
borrow across suspension. Encode writes off heap. Its output state discards
all raw words and cursors before unfencing; result-install refusal then
retains only host-owned output and the original argument roots. Iovec
scattered sources become owned immutable binary ranges before that handoff,
preserving their exact backing and resource lifetime. No ordinary moving
`replace_root` build may run while raw encode frames remain.

`external_size/1,2` is a synchronous consumer of the immutable size walker,
not a fenced continuation. OTP 29.0.5 `external.c:2181-2231` treats a size
yield as an internal error and charges no traversal reductions. Preserve its
size-only options and scalar installation without encoding output bytes.

Later, decode builds its recipe off heap, claims its exact word and
cold-slot count once (as fragment-placed young words when the young block
lacks room, B5's analogue of OTP's heap-fragment preallocation), fills the
claim in slices and publishes it with one descriptor store. Split reserves its
parts once after its search.

This amends ADR 0041's statement that a selected yielding continuation
retains only scalar state and opaque root IDs: that remains the rule for
unfenced continuations.

### Short scans run inline first

`length/1`, `lists:member/2`, `lists:reverse/2`, the `lists:key*` family,
`++`, `--`, the binary search family and the iolist family walk inline within
the process's remaining reductions times OTP's per-BIF rate, and create a
continuation only past it, charging what OTP charges at each point. BIF calls
gain access to the remaining reduction budget.

### Minor collection preserves independent old storage

The implemented physical conversion replaces B5's raw coallocation with a
stable boxed core, independent initialized young and old word/start buffers,
and a separate safe cold-slot vector with typed records. One `RegionSetOwner`
remains the authority; no raw kernel, physical selector or fallback survives.
Safe allocator-aware containers suffice. This conversion retains replacement
collection and does not establish the proposed preserving Minor below. The
wider decision remains Proposed, and its qualification requirements remain
open. Retired raw-kernel exceptions grant no new unsafe permission.

Coallocation cannot implement every OTP-admitted Minor without an old walk.
The retired coallocated old and cold offsets depend on young capacity, and
allocation growth can move the base as well. Old-to-old direct pointers then require rewriting.
OTP 29.0.5 `erl_gc.c:1430-1464` admits Minor from free old space and the old
binary-vheap limit, independently allocating young storage from stack size
and `max(size_before, need)`. Neither finite headroom nor section reordering
can guarantee preservation.

The complete module and persistent-term literal-area producers, carriers and
release consumers precede preserving Minor. Their current zero-semantic
copied bodies would otherwise invalidate any physical-old bound based on OTP
geometry. Replacement Major and subsequent literal-copy transactions already
provide the release consumer without a preserving Minor. Weak
`literal_origins` metadata is deleted at this complete boundary, rather than
scanned or rewritten around old objects during Minor.

Off-heap unread graphs also stay outside promotion. Ordinary-first root
marking keeps exclusively unread graphs above the young high-water mark in
Minor and Full; shared ordinary graphs retain ordinary aging. The actual
queue-mode conversion copies already-old queued values before relying on this
invariant. A boolean flag change alone cannot establish it. Pinned
`erl_proc_sig_queue.c::handle_move_msgq_off_heap` performs this conversion
without adding a collection. The same Inbox and owner retain authority.

The bound also requires canonical zero-charge originals, including empty
tuples, outside process direct storage. Today's tuple builder does not prove
this invariant. Charged direct families have equal physical and semantic
extent, except binary windows have one extra physical word and at least two
semantic words. At old-block creation let `P` be actual physical direct
promotion, `S` complete promoted semantic occupancy and
`R = old_heap_sz - S`. Checked reservation of `P + R + R / 2` covers later
admitted direct promotions without reserving direct seats for already
promoted off-heap charges. Old occupancy includes garbage until Full. New
families must preserve or revise the complete proof; actual safe-owner density
still needs evidence. This bound does not change reported heap sizes or allow
physical layout to select Full or fabricate allocation failure.

Minor prepares independent new young storage, the complete writable inventory,
young-only forwarding and scan state, cold-child rewrites and retirement
storage before mutation. Commit initializes only the old tail, rewrites young
cold children and roots, then publishes the new young buffers and geometry
once. Existing old object words and cold payload children are neither moved
nor read.
Cold indices and generations remain stable; the young membership index lets
Minor stop at old references before projecting their records. Dead young
payloads enter contained retirement and vacant slots advance generation.
Minor creates no new cold record, so cold-vector growth remains an ordinary
admission operation after lexical loans end.

The law forbidding old graph traversal includes qualification, admission,
accounting, validation and retirement preparation, not only evacuation. Those paths
consume committed geometry and young indices instead of full-directory
validation, old reachability censuses or whole-source retirement plans.
Each reached coordinate still checks exact starts and current slot occupancy,
kind and offset before stopping at old storage. Binary windows and overlay
tokens that carry an expected slot generation retain that comparison; ordinary
external words contain no generation. These shallow metadata reads are bounded
by the supplied roots and reached young fields; they do not traverse old object
words or children. Current inert words carry no validity certificate that
would justify removing the existing exact-locus rejection. Preserve that
boundary without a second root registry, and count its metadata work
separately from graph traversal. Safe containers retain
allocation provenance and deallocation authority. Full and Hibernate preserve
their complete-root replacement and rollback law through the same safe owner.
The cut includes every constructor, reader, builder, import, segment,
observation, transfer and retirement consumer; the old physical authority is
deleted. Fresh property, fault, allocator, density, Miri and pinned-OTP evidence
must qualify this whole change. Historical B5 measurements do not qualify it.

The complete safe physical-owner conversion may precede literal areas while
retaining today's replacement collector. It moves the active weak
`literal_origins` unchanged into the stable core and retains current
Minor/Full/Hibernate choices, generation and placement, Store/overlay and
Fragment ownership, logical stocks and work receipts. All actual construction,
append, growth, import, relocation, collection, observation, transfer and
contained retirement consumers move together; raw allocation, offset
reconstruction, typed casts, initialization ledgers and pointer retirement
are deleted. No future young index or promotion custody is added at this
boundary. Physical-byte reporting counts the actual new allocations. The
[safe-owner comparison](../perf/runs/safe-region-owner-2026-10-21.md) selects
this physical cut with fixed-work CLI CPU gains and an accepted +9.727%
median paired PSS cost for float-heavy receivers at 50K. All A/B payload arms
reach 100K; prepared-host retries and single-pair evidence establish viability,
not cold-host reliability or an unbiased 100K cost comparison. This scoped
selection does not establish preserving Minor, full S5 performance or complete
OTP geometry. Preserving Minor still requires literal areas, complete semantic
stocks and mixed-map node custody described here.

The current admission view is not the proposed bounded metadata reader.
`RegionSetRootAdmissionView::admit` uses the geometry-only detach opener,
which avoids the separate full opener's cold-directory allocation/scan, but
its external validator still reads typed payloads. The safe-owner cut needs
an allocation-free lexical admission path over the marker, initialized range,
packed starts and selected occupied-slot metadata. It checks exact locus,
root-eligible kind, shape/offset and any explicit expected generation without
either B5 opener or typed payload validation. Actual typed producers establish
payload invariants before publication; semantic readers consume them normally.
No root certificate or parallel validity registry replaces those checks.

Complete semantic occupancy is another prerequisite, not an existing B5
capability. `heap_word_observation` and `reachable_cold_heap_words` walk storage
and omit charged cold families. Geometry must include original shells for all
numbers, identities, binary windows/BinRefs, funs, magic/resource and native
representations, map containers/keys and HAMT nodes/entries, retaining actual
sharing, generation, placement and established zero-charge purposes. One
owner's committed stocks must change atomically with actual construction,
copy, update, promotion, collection, placement and retirement. Cumulative
allocation receipts and whole-Store sizes cannot stand in for those stocks.

Shared maps converge on one logical root in the existing private HAMT
kernel, with original literal subtrees and owned changed paths. Every owned
node kind, including zero-charge collision-rope nodes, carries shallow
owner-qualified Fresh/Survivor/Old metadata. Original literal nodes stay
unstamped. A birth cutoff cannot classify new literal copies into Old after
Major while older ordinary survivors remain Young.

The proposed `PreparedB5CollectionTrace` owns one fallible mixed word/node
visit and forwarding workspace. Current direct/cold marks, complete physical
events and the separate overlay rewrite memo do not provide it. The kernel
must project each reached edge under the owner loan as Old, a literal anchor
or a Young-node view before reading children. Only Young views expose bounded
indexed children and exact original opaque Arc handles, including rope nodes.
One memo shared by all roots/grafts records each Young identity, placement,
planned age and forwarding handle; origin-pair words join the same pending
work. Ordinary roots precede unread roots. Finish/retry revalidates source
identity and quiescence and consumes this same state without rediscovery.
No whole-Store census or second address registry supplies these operations.

The stable core owns one custody chain retaining every actual published Old
owned node Arc, including zero-charge ropes. This covers every first-Old
producer, both Minor promotion and post-Major literal copy/release directly
into Old. Fallible chunk preparation selects the memo rows' actual output
handles after forwarding; a source handle cannot retain a distinct rewritten
destination. Immutable original literal Arcs cannot substitute for those
owned results. Minor selects only newly Old outputs and carries earlier
chunks without scanning, growing or copying them. Its stopped publication
links the chunk with roots and ages before source retirement.

Full/Hibernate prepare a replacement chain from their output ages, normally
empty because ordinary results are Survivor. Literal copy/release prepares
custody for every actual Old destination even below a Survivor parent. Each
replacement publishes destination custody, roots, ages and stocks together
before source topology/chain retirement. Refusal retains source roots, ages,
chain, stocks and deferred/pending work and retires only candidates. Growth
and transfer carry unchanged custody when node identities stay unchanged;
terminal replacement/exit detaches it without a live destination. Detached
source chunks drain iteratively under contained retirement after loans, as
do source visit rows, before release acknowledgement. This prevents a dead
young head or rope from last-dropping an Old interior, including after
literal release. Custody consumes no packed slots and is neither roots nor
lookup/topology authority. Literal anchors keep each referenced area cohort
Old with its Old node; released-area anchors cannot remain in the result.
Young dead-slot reclamation is separate, explicit work; hidden all-cold
retirement prevalidation is forbidden during Minor.

Source-qualified Fragment heads stay distinct from semantic Store overrides.
Module exact-pair/lineage construction and original manifest ownership prove
which Store fields project original children. Interior sharing uses the actual
original Arc within one area/binding. Raw maps receive their one original
postorder topology before area publication, without child-graph copying or
resealing for offsets. Same-VM carriers rewrite owned paths into closed
payloads and retain original literal handles/areas; receiver import supplies
its own anchors. Direct literal roots, grafted children and nested payloads
share the Full/release forwarding authority. Design 3.5.1 states this binding.

One pinned-algorithm route starts from `otp_internal_hash`, replacing current
DREAM-local routes and sizing's separate rehash together. Map-valued keys need
actual HAMT topology traversal and agreement with lexical/inline producers.
OTP hashes tagged atom indexes and declares internal hashes instance-local.
Exact occupancy/transitions use the runtime's actual canonical graph;
portable-key topology is compared with OTP. Startup-table mirroring and
canonical identity forks are unnecessary. No accounting trie is added.

Flat maps own their actual keys tuple and values. Replacement shares that
tuple; insertion/removal creates it. Original resident/Fragment producers and
all readers, copy, GC and retirement consume that same ownership. Literal-key
`flatmap_merge` retains map2's identity, including with an Old target, and
establishes the appropriately aged literal cohort before the write.

These proposed choices still require the complete implementation cut and
identity, fault, resource, density and bounded-work evidence. Independent
buffers alone do not establish acceptance; current partial censuses and the
Store/overlay union cannot supply complete occupancy. The first bounded
production change moves the current owner wholesale through its existing
transactions (design 3.4.7), without a future-only allocation or metadata.

Heap sizes, collection kind, escalation, `fullsweep_after`, `max_heap_size`
checks and collection reductions come from one model of OTP's
`erl_gc.c` arithmetic over semantic occupancy, replacing the current young,
old and max-heap limits. Physical capacity never feeds an observable number.
`process_info` heap fields, `garbage_collection`, `garbage_collection_info`
and GC trace info read that model.

No old object may reference a young object. The design enumerates every
mutation point; a new one must keep its target young or add a remembered
entry in the same change.

### Literals live in literal areas

An activated module's original immutable literal cohort, including its
Fragment, HAMT stores and semantic forest, forms one shared `LiteralArea`.
Persistent values retain their original binding sources through the same
forest preparation. No payload normalization creates a coordinate space.

A whole area cannot in general use one slot plus a 33-bit object offset.
Production Fragment coordinates need a 28-bit segment and 33-bit offset;
the module planner's one-segment output and test-only compact coordinates do
not bound composed persistent inputs. The existing semantic forest also has
no complete dense object ID: it retains full Fragment coordinates, and boxed
scalars have semantic values without object IDs. Repacking it would require
a new graph/index and would lose distinct physical loci.

The process admits one complete source-slot cohort for an area: a contiguous
cold-slot block with a slot for each original Fragment segment, and a slot at
offset zero for each Store-only root. Each descriptor retains the area's
`Arc`, original source selection and block placement. The word keeps the
existing external encoding, naming a source slot and its original offset.
Children compose canonical words within that admitted block without allocation.
The original forest and dense segment directories supply source order, not a
second object registry. Structural sealing rejects unreachable objects and
retains the complete original root table. This producer must feed all of each
backing's original root locations to existing map-schedule preparation before
that backing is cached; opaque-map capture and nested-map preparation then
close over joined Store sources using existing owner deduplication. A
selected-value semantic census is not that proof. This purpose-bound complete
source preparation is required before area publication, without adding
process roots or another discovery engine. Actual source-count capacity and density are evidence
gates, rather than a one-slot claim.

A Fragment-backed map keeps its physical locus when its semantic reader uses
a joined Store. A Store-only root retains its exact Store identity without a
fabricated Fragment locus. Module lineage proves the inverse from each HAMT
state, including nested states, to its original Fragment map start; both
Store and physical projections use that one coordinate. Generic Store equality
does not establish physical-map identity. Operand, child, map-value, builder,
carrier and release consumers must preserve those selections together.

Collection retains and ages a source-slot block together without entering
area payloads. This keeps future cross-source child slots valid. Minor uses
only young cohort metadata; reached old words retain bounded shallow
validation. Fragment admission reads the existing packed start index and
sealed extent; the current full resolver reads boxed headers and cannot
serve this old-seat check. No new start index or validity certificate is
selected. Full and Hibernate compact blocks and rewrite roots through the
same complete inventory. Heap accounting counts no semantic words for
literals, while their physical records and original backing retain actual
allocation attribution. `erts_debug:same/2` follows from canonical words.
Ordinary external words have no generation bits: complete roots and
retirement prevent legal stale words; generation-bearing binary-window and
overlay leases reject stale generations. Historical inert word bits are not
guaranteed rejection after slot reuse.

The complete module and persistent-value producer, carrier and release cut
deletes B5's weak literal-origin vector before preserving Minor. Persistent
writes keep the original multi-role copy purpose and binding provenance;
lookups return that binding's area root, equal puts preserve it, and replacement
and erase use the existing single publication/release authority. The current
eligibility whitelist is not proof that every remaining copied family is
ordinary charged storage. That whole cut, source-qualified aliases across all
map forms, and block admission/retirement still require implementation and
property, fault, allocator, density and pinned-OTP evidence. The subsequent safe
owner's young cold index remains separate; historical B5 measurements qualify
neither change.

This is a narrowed attachment: immutable, VM-owned and released only by purge.
Slice 5c stays closed for mailbox and public values.

Literals are shared or copied site by site as OTP does: shared in local and
alias messages, `enif_send`-style sends and spawn arguments, through a literal
entry in the carrier's external manifest; copied into ETS, persistent terms,
ETF, distribution, `OwnedTerm` egress and Rust host replies. A literal entry is
created only after checking the area's release epoch at the carrier's commit
point; after release starts, the commit copies.

Releasing an area copies first. Purge sets the release epoch and sends a
copy-literals task to every process. A holder runs a major collection,
copies every reachable literal object of the area into its heap with one
source-qualified forwarding table, and drops its complete source-slot
cohort; staged carriers copy into their own Fragment; a fenced holder
defers. The area frees when its last `Arc` drops, so a missed holder costs
memory and never reads freed storage. Persistent-term values use the same
kind and release.

### Evidence gates

The implementation lands with:

- counter laws on real fixtures: zero yielding slices, root admissions,
  seen-set insertions and reductions per relation; zero collections and
  growths while fenced; zero root-slab entries per encoded or decoded value;
  zero continuations for in-budget scans; zero old object words and cold
  payload children visited per minor collection, with shallow metadata checks
  bounded by roots and reached young fields; zero heap words copied per
  literal use;
- pinned-OTP differentials for `heap_size`, `total_heap_size`,
  `garbage_collection`, `garbage_collection_info`, collection counts,
  reductions and `context_switches` across minor, major, `fullsweep_after`,
  `min_heap_size` and `max_heap_size` scripts; relation results and
  reductions across every family, including mixed map representations; ETF,
  split and scan reductions; literal heap exclusion, aliasing, message sharing
  and purge with live holders;
- property models: the relation kernel against a detached reference, the
  fence against random deliveries, requests, exits and transfers, and the
  collector against a fresh-copy oracle with forced collections after every
  mutation-point operation and an unchanged hash of old storage after every
  minor collection;
- fault injection at every reservation and in every commit, and Miri over
  owner-derived tagged pointers, independent-buffer publication, slot vacancy
  and reuse, and literal-area slots;
- the interop checks of the structural-change compatibility analysis, with
  literal-bearing payloads through native hosts, fibers and typed mailboxes;
- 10K and 100K process density rows with all independent owner buffers, the
  cold arena, fence word and young index included.

## Consequences

- Relations, codecs and collection cost what OTP's do. Projected ETF ratio
  after S1 to S5 is 2.9 at the plan's removal fractions and 1.0 to 1.5 at the
  mechanism floor; the parser falls to about 1.5 to 1.7. The laws, not these
  projections, gate acceptance.
- ETF reductions equal OTP's 4.02M for the 500-iteration row, and
  `process_info` heap fields, collection counts and GC reductions follow
  OTP's arithmetic. The open max-heap "failed Minor then refused Full" case and
  the literal and persistent-term heap-size rows of the parity register close.
- A relation on an enormous term no longer yields. Its latency equals OTP's.
- A process that touches a large literal no longer carries a private copy.
- Purge now has work to do before an old generation's literals are freed, and
  copying is asynchronous, as in OTP.
- `TermRef::exact_equal_bounded` leaves the hidden BIF-author surface.
- One safe physical owner replaces coallocated B5 through its complete
  producer and consumer boundary. No new unsafe grant, crate, layer edge,
  runtime selector or BEAM-visible extension is introduced.

## Alternatives rejected

- **A cheaper rooted engine.** A four times cheaper root admission and memo
  still leaves `=:=` tens of times behind and keeps reductions OTP never
  charges.
- **Allowing collection between codec slices with cheaper roots.** OTP's
  answer is the fence; any rooted design pays per value for a guarantee OTP
  does not need.
- **Retaining coallocation with more headroom or reordered sections.** An
  admitted Minor can independently grow young storage while old-to-old
  addresses must remain stable. Fixed headroom cannot close that boundary.
- **Promoting every survivor.** It drops OTP's high-water aging and changes
  observable GC information and cadence.
- **A VM-global literal word space.** It needs a registry read on every
  projection and lets a holder that release missed read a reused area.
- **Copying literals into messages.** It diverges from OTP's receiver heap
  sizes and costs a copy per send.
