# `dreamvm-term`

`dreamvm-term` owns DREAM's BEAM value representation, canonical identity
wrappers, scoped value operations and detached value ownership. It is a
foundation crate, not the application authoring API. Rust applications use
owned values through `dreamvm-native`; `dreamvm-gc` owns the process heap.

Layer: 4 (`crates/xtask/src/main.rs::layer_map`). The crate performs no I/O and
owns no scheduler, process table, atom quota, ETF codec, exception state or BIF
registry.

## Representation and access

The ordinary 64-bit runtime stores inert `ExecutionWord` values under one
`RegionSetOwner`. Copying or dropping a word grants no read, retention,
mutation or release right. Raw constructors, owner coordinates, pointer
recovery and descriptor mutation remain private. Higher layers read through
`RegionSetTermRef` and purpose-specific owner operations.

RegionSet uses safe initialized young and old word/start buffers and typed
cold records. One optional allocator-aware core retains publication geometry
and cold storage. Cold records retain stale-reference
generation separately from Fresh, Survivor or Old allocation age; their kind
comes from the typed variant. The cold directory keeps stable ordinals across
Minor collection; its `cold_len` is the directory extent, while occupied count,
Young enumeration and the LIFO vacant-slot index are maintained separately.
Vacancies retain their generation so reused coordinates reject stale words.
Allocation origins follow buffers through replacement and transfer. Rare
resource shells use allocator-attributed boxes; bookkeeping withdraws the box
extent and releases its allocation before invoking the contained finalizer.
Raw and coallocated representations grant no current unsafe permission.

Internal PIDs use an immediate execution word with the owning core's retained
VM domain supplying their implicit node identity. Construction proves exact
Internal provenance; tracing, collection and same-VM message copying need no
cold seat or identity clone. Portable projection reconstructs the canonical
PID under the owner borrow, including after VM terminalization. Detached
Fragments retain their existing PID object shape and VM provenance. External
PIDs keep their canonical node leases in typed cold records.

Normalized BigInt values live inline in RegionSet direct word storage: an
`ObjectKind::BigInt` header, a sign word and normalized `u64` limbs. Physical
storage uses `2 + limb_count` words while the semantic stock retains OTP's
`1 + limb_count` charge. `ColdRecord::BigInt` is retired. Checked projection
validates the sign, extent, nonzero high limb and magnitude outside Small range.

Finite float construction stores a boxed header and one raw payload word.
The payload contains no execution-word child, even when its bits resemble a
reference. Copying, collection and projection validate the finite extent and
preserve signed-zero bits. Detached Fragments keep their existing float shape.

Ordinary internal references store their exact ID length in a checked raw
boxed leaf under the core's VM domain. Their packed physical extent is
independent of canonical heap accounting, including four-ID references.
Fragment import and literal retirement translate the unchanged Fragment shell
into that leaf; message copies expand ordinary occurrences and retain literal
identity. External references and actual magic payload leases keep cold custody.
Cold reference admission rejects Internal carriers. Rare external reference
shells use allocator-attributed boxes whose exact bytes are withdrawn before
retirement or unpublished-tail rollback.

Projection validates the exact live owner, publication, domain and selected
coordinate. Direct values require a valid range, exact start and object shape;
cold values require an occupied slot of the right generation, kind and extent.
A copied word from another owner cannot qualify a payload. Children remain
under their enclosing qualified source. No semantic view survives owner
mutation, collection or resident handoff.

`RegionSetTermRef::with_tuple` checks the exact tuple once and lends a
`RegionSetTupleRef` only for the read callback. Its arity and coordinate stay
under the same immutable source, so related field projections reuse that
checked tuple without turning each child into a cached root. `tuple_arity` and
`with_tuple_element` remain the single-query conveniences over this scoped
view.

`RegionSetSegment` and callback-scoped read loans may reuse qualified geometry
and an immutable source within one exclusive scope. Mutation invalidates that
geometry. Higher-ranked callbacks prevent projected values and readers from
escaping. Purpose-specific list and tuple projections use that same current
segment geometry, preserving source and selected-child checks before any
output changes. Direct owner callers retain ordinary reader admission.
The optimization does not create a cached root authority or weaken
current-domain and wire-identity checks. An immutable loan reuses its opened
source for immediate children even when it has no segment geometry. ETF
classification joins that source and the original decoded word directly to
the same coordinate and payload validator, without a duplicate root admission.
Bounded text serializers use a compact borrowed scalar/header projection rather
than carrying owned identity shells for every value. Unary tuples project their
child under the same checked header. Bounded list visitors reuse the original
source while preserving each cell's checks and unpinned domain liveness.
Binary and bignum payload
readers retain their own complete validation. Literal byte readers use the
sealed public start and original manifest without repeating a full span walk
or admitting an Area.
Geometry is reusable only while the
segment retains its actual term-domain pin; structural validity alone cannot
stand in for domain liveness.

The [term and heap design](../design/term/term-heap-kernel-migration.md) owns
the cross-crate storage contract. The
[holder inventory](../design/term/execution-word-holder-inventory.md) owns
root categories and transfer frontiers.

## Root, build and transfer boundaries

`ProcessHeap` embeds the sole process `RegionSetOwner`. Its nonescaping
`ProcessTermScope` joins the complete inventory supplied by the actual
execution owner. Registers, stopped tasks, messages, signals, traps, module
literals and detached metadata remain rooted by their owning layers. A term
operation cannot invent an empty inventory for an already published process.

`ResidentProcessDictionary` is the move-only owner of one process's actual
linear-hash bucket roots. Its used-slot extent comes from the bucket vector;
live key/value tuples and collision conses are ordinary direct heap objects.
Checked entry readers bind every tuple and cons to the original RegionSet.
Dictionary-specific private edits require the mutable owner and heap: an
immediate replacement changes only a tuple value, while an interior collision
unlink points to the existing older suffix. A preallocated candidate publishes
changed bucket roots and entry count after the same cohort build has produced
the BIF result and rewritten the complete inventory.

`YoungCursor` writes cons, arbitrary-arity tuples and finite floats under one
exclusive segment loan. Inline atom-list, bounded reverse and tuple-update
consumers compose the same primitives with qualified source reads, without
separate physical writers or storage caps. Reverse keeps its existing
consumer-side reduction admission. Commit publishes the common suffix and occupancy;
drop restores initialized vacant words, packed starts, cold generations and
free-list order. The segment's scoped construction callback keeps the writer
in place through private finalization. Explicit cursor users retain consuming
commit; no borrowed publication method exposes a reusable finalized writer. Tuple and map callbacks can construct completed children through the same
cursor without a field buffer. Each outstanding reservation retains its own
completion debt, so a caught fill failure cannot publish an unfinished child.
A partially filled tuple cannot commit. Proper lists and lists of equal-arity
tuples qualify their supplied field cohort once before reserving the common
cursor suffix. Tuple lists admit their complete spine and tuple payloads in
one extent, retaining the spine-first layout and exact word accounting. A
caught tuple-list capacity failure remains uncommittable. Inline-binary
cohorts likewise reserve their producer-measured aggregate extent once, use
the common header and byte packing, and retain separate physical and semantic
stock. Emitted count or extent mismatches reject the unpublished cohort.
An original tuple-field slice is qualified as one cohort after reservation;
callbacks retain per-field checks
before invoking the next fill. Packed starts use bulk interior and vacant
bytes, preserving boundary nibbles, private heads and Fragment placement.

A bounded direct arithmetic path reads qualified Small or inline BigInt
operands and writes addition, subtraction and multiplication limbs into the
vacant young tail. It normalizes the result, demotes fitting values to Small,
and publishes physical extent and semantic stock through the same segment.
Capacity and unsupported arithmetic retain the ordinary fallback.

Private zero-root construction owners may discard their complete contents for
scratch reuse. Reset advances the publication identity, retires typed owners
with panic containment, and clears the previous live words and packed starts.
Spare direct capacity remains canonical and initialized. No root, pin, detach
session or semantic workspace may survive that reset.
Fresh moving drafts initialize only their live start prefix in ordinary work;
armed fault selectors retain the original full-capacity checkpoints.
Sequential decoded events drive a compact pre-order stack through the same
field writer. Frames retain destination fields and depth, while one mutable
source supplies each event directly. One logical completion debt spans the
whole traversal, including a caught child failure. Event transport borrows canonical atom and identity
payloads from its reader, keeping owned identity state out of ordinary scalar
and container events. The reader retains each borrowed payload through its
construction; destination identity validation and retained ownership stay in
the writer. Its reader supplies only the next event; unpublished
reservation handles remain private. Event layout reports known direct extent, cold
seats and physical pressure from the writer's representation, including
normalized integer limbs and ordinary binary lease records. Integer events
write their final normalized magnitude directly; bitstring events preserve the
exact visible extent and clear unused padding bits. Decoded maps fill final
Flat fields or private HAMT leaves before canonical ordering and routing.
Inner routing depth is bounded by the hash width; nested keys finish through
the iterative child writer first. Large-map layout initially counts leaves,
with additional inner nodes admitted by the same transactional capacity
check. Duplicate keys reject the complete unpublished result.
Canonical identity events validate their Internal provenance against the
cursor owner, then retain External node membership in that same VM before
installing their final cold descriptor. Their stock follows the canonical
identity's actual representation. Wire-specific native record, closure, export
and LOCAL metadata stays in the ETF continuation; sequential construction
events expose only the supported value and collection primitives.
Measured cold admission reserves the
existing directory, Young enumeration and free-seat backing before the cursor
opens, accounting for reusable vacancies separately from directory extent.
The segment requalifies geometry after that reservation. The process heap owns
encode-fence admission and committed construction charging around that loan.
Byte-aligned binary-part results use the same cursor with the existing backing
qualification. Fresh heap binaries use inline words through the binary limit
and typed leased backing above it. The commit report separates construction,
physical pressure and new binary-policy credit. Private lease admission and
its complete public window form one compound transaction; preflight refuses
insufficient direct or cold capacity before allocating the backing.
FlatMap updates resolve a complete pair cohort on the stack and publish one
keys/value result through the same writer. Immediate keys, binary keys and
tuples with immediate fields share a bounded comparison loan. Top-level atoms
retain physical registry order; tuple descendants use canonical atom names.
Separately allocated equal keys replace the original association, retaining
its keys tuple when no key is added. Exact missing keys publish no map, and
capacity refusal rolls back the complete tail before instruction-boundary
growth. Binary comparison admits its possible chunk work before reading the
payload. One comparison/hash work receipt covers the complete cohort, including
promotion and the remaining HAMT updates. Unsupported or exhausted comparisons
keep the yielding owner.
Bounded HAMT key decisions use the same current route and direct point
writer. Exact cohorts prove every key before writing, and a full small map
promotes through a fixed bank of its original pairs plus the new association.
The remaining pairs continue under the same unpublished transaction. Full-hash
collisions keep canonical key order, including atom names. Unsupported or
budget-exhausted key decisions retain the existing semantic point owner.
Direct HAMT point preparation retains a validated logical route rather than
word/start staging vectors. Its fitting commit replays one sink-backed writer
under the exact publication and descriptor; replacement drafts use that same
algorithm directly. Collision children project on demand. Private node tags,
semantic stock and draft word-fault checkpoints retain their existing roles.
Prepared cold leaves, immediate map-snapshot batches and sealed cons recipes
also use this cursor. Builtin resource returns can mint their magic-reference
identity directly through the owning VM's existing registry before the same
cold writer publishes its shell. Refused capacity preserves the original
resource and all committed stock. A cold leaf preadmits its exact Fragment receipt, directory
seat and accounting before moving a normalized integer magnitude or magic
payload out of its original recipe. Scalar snapshots retain their semantic
batch admission and complete-root growth, then publish the list cohort once.
Cons dependencies resolve from their validated node offsets under the same
writer; complete-root growth retains its original inventory and refresh rules.
Sealed tuple fields resolve directly from their original value ordinals without
an initialized word buffer. Binary-match context admission retains only its
qualified cold record and necessary output cohort before the shared writer
claims the observed seat. Source window, cursor and backing identity checks
remain under the original immutable loan.
ETS candidate buckets compose the same cursor with borrowed immutable roots.
Tuple arity, object count and complete direct extent have no ETS-specific
storage cap. A fallible traversal stack retains only source views and write
positions while filling actual destination fields. Ordinary nesting uses its
inline reserve; deep compound graphs grow that scratch without native
recursion. Leaf copies complete before entering that traversal bank. List
spines reuse one continuation instead of growing the stack.
Numeric shells, canonical identities, resource and magic owners, binary
windows, fun environments and native-record definitions keep their original
source custody through copying. Store maps use their actual HAMT topology;
small Store maps restore physical Flat key order. Typed private children remain
private through publication and collection. A logical copy reservation covers
fresh cons-tail links, so a caught copy failure cannot publish a partial list.

Fitting nonmoving construction validates the source cohort and prepares every
word, typed record, output and fallible reservation before publishing the tail.
On-heap same-VM resident message copies of small immediate, tuple, cons, finite
float, and local-reference trees encode directly into the destination Young tail
without opening a general segment cursor.
Existing roots and publication identity remain unchanged. The scalar tuple
cursor accepts only ordinary Heap builds. Incoming tuples retain their
strict original Heap/Fragment placement through generic tail staging, including
when entered through the public fitting-build operation. A capacity or shape
miss retains the original prepared source for complete-root moving
installation. Moving builds, imports and collections validate and rewrite all
required roots before swapping owners. A moving scalar result retains its
complete rewrite receipt in the commit until the process consumer publishes
those roots. Auxiliary unchanged-root storage cannot replace that receipt. No independently reusable root map or
unpublished staging coordinate becomes a current resident root.

Completed root outputs retain an inline singleton through the same cohort
carrier used by process publication. Wider output storage is admitted before
publication. Cohort presence is independent of length and heap stock: nil and
empty tuples remain one-role outputs, and an empty cohort remains distinct
from an ordinary single-result transaction. Consuming traversal uses that
carrier directly while retaining its original admission and Fragment custody.

Fused owned-result builds, incoming owned-message batches, and
`ExportSelectedRoots` Fragment copies admit imported and generated cold records,
including qualified immutable leased binaries and shared binary carriers, as one
cohort before preparing their shared tail. Vacant directory seats retain their
current generations, shared binary carriers initialize once across windows, and
generated logical ordinals map to the remaining admitted seats. Nonmoving
binary-tail commits precompute exact new young binary virtual-heap credit and
refuse accounting overflow before mutating the published owner. Every generated
cold edge, including FlatMap keys and values, uses that mapping before
publication. Fitting ETS row/list results and off-VM binary message/reply
installs preserve the owner and existing roots after collection creates
vacancies, including when they contain imported floats, boxed integers, and
leased binaries. Shape and capacity misses retain the complete-root replacement
path and its original binary accounting and source retirement.

Source-free single scalar and cold-leaf builds retain a compact semantic
recipe through resolution, refusal and transfer. They do not allocate graph
value, node or placement tables. A second value, structural construction or
cohort selection promotes to the graph builder with fallible admission under
the originally captured allocator. Sourceful sealed builds and suspended
recipe construction use the graph builder directly; admitted unused values
still resolve normally.
Fitting cold leaves enter the same checked tail writer with one prepared
record. A capacity miss retains that leaf for complete-root installation,
without reconstructing graph tables. Normalized integer payloads and contained
resource or magic-reference payloads retain their original custody until all
fallible publication work completes.

Prepared plans and resumable workspaces retain exact sources, local root
ordinals, charged progress, immutable backing and allocation origins through
retry. Selected ETF build sessions also retain partial construction and map
ordering, per-key hash events and shared route placement across bounded
advances; exact duplicate keys select the last input value. Maps above the
small-map limit retain their actual output HAMT route before any parent key
hash or destination sizing. Fitting and replacement writers retain its public
head and private start roles. Direct removal crossing the small-map boundary
uses the existing Flat writer and leaves the original map usable. A session
allocation rejection discards partial construction while the
codec retains its original retry recipe. Builders do not publish values by
themselves.

Pins and transfer carriers are move-only, inert custody. They expose no
projection, root visitor, remapping or installation authority. Restoration
requires the original publication receipt, owner generation and original heap,
even for an equal immediate in another same-VM heap. Whole resident transfer
must separately move and seat the original heap and complete inventory.
Fallible forward and inverse storage admission precedes withdrawal; refusal
preserves the complete original workspace. Restoration preserves charged
progress and receipts rather than minting replacement pins.

Deferred collection retains its source generation, complete roots and
exclusion result. Source mutators must remain quiescent until it resumes.
Refusal allocates no destination and preserves source coordinates and ages;
scalar equality cannot substitute for that freeze. Current checked storage
validation remains the memory-safety authority.

Temporary owner transactions move the whole owner. Normal completion restores
it before the caller resumes. Unwinding contains retirement of the moved owner
and leaves the borrowed holder terminal; it cannot reconstruct a partial owner
from a handle.

## Detached values and external resources

`OwnedTerm`, Fragment roots and owned cohorts retain complete values across
process, table, literal and Rust boundaries. Bounded small compound messages
whose nodes contain immediates, floats, internal PIDs, local references,
small Direct Flat maps and byte-aligned inline binaries may cross scheduler
boundaries in a compact `PortableSmallMessage` carrier. Scalar immediates and
immediate pairs stay inline without allocation; wider small graphs use one
box and install without Fragment manifest tables. Maps admit at most eight
pairs and require a Direct keys tuple, except the empty map's intrinsic empty
tuple. Literal keys tuples retain the ordinary literal-aware copy path.
The tree carries at most 64 binary bytes and preserves exact semantic copy
pricing separately from physical storage. Aliased graphs, larger values,
leased binaries, resources and external identities use the ordinary Fragment
session. Same-VM `OwnedTermCohort` imports of up to four roles
use the same nonmoving Young-tail installer before complete-root replacement.
Under a live `YoungCursor`, persistent and owned Fragment
tuples whose elements are all immediates copy in one flat pass without frame
allocation, immediate `LocalPid` projections read or rebind the owner's
validated VM domain without opening a full segment source, and immediate-keyed
ETS, `persistent_term`, and `PersistentMapStore` root lookups hash and compare
validated immediates directly without constructing a semantic workspace, while
`PersistentMapRejection` boxes cold diagnostic payloads within two machine
words. Detached carriers never borrow a process heap
or running execution word. Cohorts preserve the relationship among payload,
trace label and other semantic roles during import, cancellation and final
release.

The removed owning runtime `Term` is distinct from the Rustler shim's public
`Term<'call>`, a scoped callback value. The public `OwnedTerm` and ETF structural
`EtfTerm` likewise have different ownership and encoding roles; neither grants
RegionSet projection or replaces a complete resident inventory.

Fragments retain their binary, magic-reference, resource and external-identity
manifests until their final backing owner retires. Manifest acquisition and
sealing are fallible before publication; rejection preserves source custody.
Resident-origin detachment keeps source discovery, literal planning, output
construction, structural validation, and manifest preparation in one resumable
session. Starting the session fallibly admits its allocator-origin operation
core once. Seated and transferred wrappers retain that same core, with the
original publication receipt qualifying custody conversion. Cancellation moves
the core into a retirement-only wrapper without allocating. Its work receipt
counts physical preparation separately from BEAM reductions. Collection
requalifies the source relation while preserving prepared output; the final
carrier pin and publication remain atomic. Immediate internal PID nodes retain
their exact identity across traversal and prepared-output refresh; literal
retirement can change their source coordinate without changing the Fragment
shell.
Each traversal and literal-copy batch retains its exact resident-root count
through refresh and publication, while actual collection visits the roots.
Synchronous term and GC adapters drain this same session, and their callers
retire cancellation owners after the corresponding source or heap loan ends.
Concrete carrier ownership does not expose an attachment, partition or
reacquisition protocol. Store-backed maps retain their immutable semantic
forests transitively, including nested Fragment maps. A pull visitor can retain
the exact current byte-aligned binary after inspecting its begin event, before
reading any chunks. The original geometry is checked before range normalization;
only that binary's queued suffix is pruned after successful range admission.
Parent and sibling work and the original source remain under the same cursor.

`ResourceRef`, `MagicPayload` and native resource binary leases retain typed
payloads without exporting execution-word authority. OTP resource emulations
use magic-reference shells with ordinary reference semantics and weak same-VM
recovery while retaining the actual resource allocation. The weak builtin-resource
registry sweeps at a geometric live-entry threshold, retaining identity reuse
without scanning the complete table on every resource birth. `MagicPayload`
contains a panic from its final destructor and forgets the panic payload; it
cannot retry destruction. A separately returned `Arc` has ordinary Rust
ownership. Terminal cleanup contains each independent role and continues after
an incident. Priced magic payloads retain the producer's immutable original
backing size in bytes. Each resident shell records whether that backing is
settled in process binary policy: birth and same-VM recovery settle it, copied
shells defer it, and actual collecting movement settles it. Internal plan
duplication and retained Fragment relocation preserve the shell's state. Opaque
unpriced extensions carry no authenticated backing charge.

## Value semantics

All observable value operations must match pinned OTP. Semantic equality,
ordering, portable hashing and physical identity are distinct operations.

Same-owner exact equality reads qualified direct tuple and cons slices under
one immutable source. It decodes each child only when visited, with inline
continuations and fallible spill for deeper graphs. It directly validates and
compares inline BigInt, finite Float, local Ref and inline Binary leaves,
plus byte-aligned leased Binary leaves, including inline-to-leased comparisons.
Map, cold and unsupported binary subtrees use the existing semantic comparator.
Equivalent numeric equality keeps its independent relation.

- Canonical Small integers occupy signed i60, `-2^59..=2^59-1`. Spare encoding
  bits do not enlarge the domain. Larger integers use normalized BigInt
  storage. Float copying preserves signed-zero bits.
- Exact equality distinguishes integer and float values. Equivalent equality
  compares their precise mathematical values without rounding through f64.
  Map keys use exact equality through their entire graph, including values
  inside a map used as a key; ordinary values inherit the caller's relation.
- Total term order distinguishes integer and float keys; arithmetic order
  compares mathematical values. Map ordering compares every key before values.
  Atom ordering uses canonical names where BEAM semantics require it, rather
  than assuming packed registry order is lexical order.
- Synchronous resident equality and ordering have no fixed work or depth
  cutoff. Traversal scratch is fallible. Typed allocation refusal remains
  distinct from malformed storage. Budgeted engines preserve explicit work,
  retry and malformed-cycle handling for their consumers.
- Admitted graphs are acyclic: safe builders accept prior opaque handles,
  updates copy, and Fragment sealing rejects a gray-node revisit. Test-only
  malformed storage does not extend the admitted graph contract.
- Physical identity for `erts_debug:same/2` comes from an owner-joined boolean
  observation, never exposed words. Internal PIDs and Ports compare by exact
  VM-local identity; references, external identities and other boxed values
  retain physical object identity.
- The empty tuple is a canonical zero-allocation intrinsic, equal to imported
  legacy Tuple0 and ordered before nonempty tuples. Hashing and ETF still see
  an ordinary arity-zero tuple, not an OTP immediate. Domain and root checks
  remain mandatory.

`BifRef`, `BifResolver` and `BifSymbolizer` supply stable BIF operand identity;
`FunKind` supplies the shared local/external distinction. These types do not
own dispatch or execution.

## Maps and native records

Resident Flat and HAMT maps use checked direct allocations and share one
semantic map contract with literal Areas and immutable Fragment maps. Comparisons, exact hashing, portable hashing and
complete lookups include compound keys and retain each source's actual owner.
A decoded map path is not a new map authority.

The bounded direct probe accepts resident `ExecutionWord` keys and borrowed,
unbound `PublicLiteralAreaRoot` keys across FlatMap and HamtMap storage. Hashing
and exact key comparison borrow the original qualified sources without
creating a `ColdSlot` literal-area admission: no read creates an Area admission.
Unsupported shapes or exhausted work return to the full semantic path.

Bounded exact lookup returns `Present`, `Absent` or `Undecided`. A returned
resident value word remains owner-qualified; an immutable Fragment value may
require import and therefore have no resident word. A complete Flat scan can
establish absence. Unsupported keys, exhausted work and unreadable storage
remain `Undecided`, leaving the instruction unchanged for its resumable path.
An optimization cannot certify a miss from an incomplete scan.
A destination read loan can also return the original word of an activated
map's compound value when that exact Area is already bound. Borrowed source
provenance, VM identity, public object location and the current binding are
checked before publication. A child-only import supplies the same whole-Area
binding; closed admission does not revoke it. Nested Store projections require
an unambiguous original object location within the shared work budget. Missing,
ambiguous or exhausted value projections keep their importing fallback. The
ownerless semantic query continues returning a compound marker.

Map iteration preserves canonical route and collision topology. Physical
Flat order uses registry order for the top-level atom run and exact term
order elsewhere, distinct from canonical term order and packed HAMT paths.
Resolved root, staged and imported keys pass through the same paired-row
finalization before either fitting or moving publication. A copied map
requiring a changed physical order owns its replacement keys tuple;
independently rooted source tuples retain their contents and aliases. Exact
full-hash collisions retain all remaining routing levels before the
collision tuple. Routing hashes qualified keys with the pinned OTP internal
stream, including the continuous state through nested maps and the actual
typed HAMT nodes of each source.
Immutable literal forests resolve their root owner coordinates during
preparation. Inline roots continue borrowing their original immediate payload;
resolved descriptors retain no self-reference or additional payload owner.
Their backing participates in semantic workspace admission and retained-byte
accounting. Bounded activated HAMT queries project the leaf already borrowed
from the checked map instead of resolving its route again. Activated Flat-map
queries borrow one checked map and keys-tuple projection for the whole scan.
That view borrows its original prepared source and canonical pair-index slice;
field values and literal origins retain their semantic ordinals. Neither the
view nor its source escapes the callback, and no new owner or cache is added.

Canonical map births use Flat nodes through the Flat limit and actual HAMT
nodes above it. Copy and module-literal preparation use the same admitted
route layout for hashing and output. An immutable Fragment whose older
physical map shape crosses that limit keeps its original cohort and identity;
the fallible semantic preparation for each operation owns a canonical Store
projection until that operation completes. Repeated operations on such a
Fragment may repeat preparation. Ordinary canonical maps read their actual
nodes directly.
The uncommon operation-owned Store preparation charges key hashing and
comparison to the same semantic workspace budget. It admits a conservative
HAMT construction bound before allocation, then counts retained Store nodes
through their physical event cursor. That construction bound is a capacity
admission limit, not a measurement of allocated bytes.
Bulk comparisons release the charge for temporary Fragment plans when each
comparison drops them; reusable workspace vector capacity remains charged.
Keys whose OTP internal hash uses portable value fields retain pinned route
geometry. Immediate atoms use runtime atom-table indices, while external funs
use instance-local Export identity. VM-local ports use the full 60-bit
canonical number in DREAM's local route. OTP 29.0.5 first permutes a
local port number through its physical port-table layout in `make_internal_port`
(`external.c`, `erl_ptab.h`, `erl_ptab.c`); that permutation depends on `+Q`.
DREAM's PortTable has a different physical layout, so local route checks require
one projection across semantic sources and port-table settings rather than a
cross-VM container word count.
Structural Fragment HAMT heads and bitmap nodes store their bitmaps as raw
scalar words; heads store the pair count the same way. Their child links
retain private map allocation roles.

Direct and literal-area HAMTs select incremental iterator terminals directly
from their actual packed child-rank paths. The original rooted map qualifies
source-free leaf checkpoints across collection. A selected association uses
one entry facet in the same per-role schedule and ends after that entry;
whole-map snapshots retain their sequential cursor and canonical ordering
facets. Direct leaves carry no cached hash.

Direct and literal-area HAMT snapshots preserve Representation order with one
resumable typed-link cursor. ExactKey snapshots retain source-free leaf
checkpoints and admitted key roles for sorting, then project values on demand
and retain admitted value roles in the snapshot root inventory. The yielding
lexical comparator orders those keys. Each selected key or value is requalified
from the current public map root, so collection can move the owner between
steps without retaining HAMT coordinates or private links. Literal-area roots
use their actual word offset; private HAMT links never become public map roots.
Fallibly admitted per-role schedule entries hold cursor and comparator state,
keeping generic semantic tasks small. A source-free request retains its parent
role, pair count, initial position, order and direction across retries and
collection. Clearing drops schedule contents and inner ordering buffers while
retaining the outer table capacity.

Representation snapshots batch immediate Direct and literal-area keys or
values through a source-free cursor copy. A compound front leaves the original
cursor unchanged for ordinary semantic-root admission. Fitting prefixes use
qualified local pins; growth admits the complete inventory. Publication commits
the resulting cons list and cursor together. Published key and value roles
retire only at the semantic-root tail without pending admission. Scalar roots
need no identity cleanup. An isolated Direct representation snapshot also
retires its final compound identity when no comparator, binding, lookup or
other schedule retains that role. The original map and committed result cons
retain the graph. These batches do not alter collection policy.

Flat replacement and removal receipts retain canonical membership ordinals.
The stopped writer resolves the selected source key to its physical slot
before indexing values. Insertion positions and promotion hashes retain
physical loader order. Replacement preserves the original keys tuple,
including a tuple retained in a literal area.

Flat merge reuse belongs to one private operation in the existing rooted
semantic workspace. It derives the original key tuples, proves strict-subset
membership with bounded descendant admission, and retains the right head
when the left keys are a subset. Equal-size operands instead prove exact
equality of the complete original key tuples through that same bounded
workspace before any raw tuple substitution. Its original source receipts
reject operand substitution. A scoped mutable workspace loan into actual
collection checks the original sources and every admitted comparison role,
then refreshes from that collector's rewritten buffer in its allocation-free
commit. Minor, Full, Hibernate, deferred collection and retired Area copying
preserve completed and in-flight comparisons this way. Signal-fold term
construction carries the same loan through its original moving or tail-publication commit. Native mailbox builds with reference events, owned
message imports and fused owned payload recipes carry it through their
existing reservation and commit boundaries as well, so repeated arrivals
cannot discard a yielded merge's work. Public raw-slice refresh discards
Flat merge proof; its next bounded advance rebuilds the scratch bank and
starts over. Generic comparison entrypoints cannot supply or replace its
completed proof.
Cached object locations check the existing canonical identity entry before
field, loader, byte, header and hash reads. An admitted object child has an
object-qualified value location, so changing its root to a scalar cannot
change the comparison. A projected child awaiting canonical registration
retains its original projection need; registration and stopped rewrite rederive
the exact edge before accepting either pending role. Logical seed aliases and
scalar snapshot roles retain their own source contracts. Direct HAMT sorting derives its initial key
locations from the immutable entry checkpoints, using the existing scalar
checkpoint or admitted object role rather than trusting a changed bank slot.
For exactly corresponding original key tuples, a literal-left, nonliteral-
right keys tuple permits the private final graft selected by OTP
`erl_map.c::flatmap_merge`. The exact Area binding is co-aged with the
target before its keys field changes. Young-index search is resumable.
Ordinary replacement preserves the existing Young-index order and appends
imports after it, so the cursor keeps its position. The existing collection
layout generation resets only that cursor when GC changes the index. A
private Young-order revision likewise resets the cursor if another merge's
removal moves an unexamined binding behind it. Revision overflow refuses
before mutation; the commit leaves the layout generation that qualifies
retained Fragment spans unchanged. Ordinary replacement preserves this
revision with the existing index.
Publication changes neither binding identity nor ordinary allocation
stock. Abandoned owned keys remain occupied until collection.
The read projection used by `erts_internal:map_to_tuple_keys/1` returns this
actual tuple through the same checked Direct and Area shape authority.

Tuple-update recipes accept initialized Direct tuples and checked Area tuples
in the current draft. Unchanged Area children retain that binding in the new
tuple; updated fields use the original recipe. Shape and arity failures discard
the private draft and leave the original owner unchanged.

Native records retain the actual definition tuple as their sole metadata
owner, including field order, portable hash, module, name, export flag and
keys. Public enumeration retains declaration ordinals, including repeated
field names. Comparison, relocation, copying, detachment and GC visit that
actual definition and every value. Shallow updates preserve the definition
edge. Instance accounting is `2 + field_count`; ordinary definition children
count independently and module definition children retain literal provenance.
An ordinary empty Native graph has pinned OTP's eight-word geometry.

Scoped map-field and list visitors return borrowed views or scalar results
under the original owner loan. Proper, improper, stopped and cycle outcomes
remain distinct. No callback may export a resident word or Store root.

## Binary and bit-syntax ownership

`BinaryBuilder`, build flags and typed errors assemble bits into a reserved
buffer. Scoped builders can borrow fixed output storage; retained builders own
their original growable vector. Both use the same segment and padding writer.
A prepared owned output can move directly into the cursor's ordinary lease and
window publication without another payload vector. Completed buffers can also
admit a retained owner before withdrawing their vector, then lend it to ordinary
binary result recipes across allocation refusal. Native return writers check
the complete result's direct and cold extent before withdrawing any buffer,
including both binaries and the enclosing tuple for a pair. The cursor installs
large retained buffers without copying, and rollback leaves their original
backing available to the ordinary prepared-binary fallback. Small results
follow the inline rule; larger results keep that original allocation through
plan retries. Only the owner publishes a binary or bitstring. Semantic size limits
remain distinct from recoverable host allocation failure; oversized results
can reject before host output reservation and face the same limit at final
publication.

Binary equality and hashing observe visible bits rather than backing identity.
Unaligned windows and partial-byte padding normalize correctly. Borrowed and
owned projections preserve the exact bit extent and backing lifetime. A
retained range reports its complete original allocation charge, including
bytes outside the visible slice; inline bitstrings report complete bytes.
Imported backing retains the producer's allocation origin. Native resource
leases use their allocation's original semantic size for referenced size,
binary observations, and policy credit. Their selected window remains the
physical storage accounting input.

Ordinary immutable lease records retain their storage inline. Their bounded
physical charge shares a word with generation, borrowing, purpose and settled
policy flags; policy size still comes from the original semantic allocation.
A charge outside that bound, a writable epoch or a nonstandard policy credit
retains the full descriptor in an allocator-attributed box. Shared read loans
borrow either representation without cloning storage before COW admission.
Cold records fit within 32 bytes and directory slots within 48 bytes, retaining
the full stale-reference generation. Exact box bytes remain part of owner
accounting through rollback, movement and retirement.

Fresh host windows through 64 bytes follow the existing inline copy rule;
larger windows retain their full backing extent. Captured source values may
retain their original descriptor even when small. Whole native resource
binaries retain the resource association; checked ordinary subranges follow
the ordinary small-copy rule. Large BEAM match views preserve original bit
offsets across Fragment detachment. Retained literal-area binaries use the same
exact source window and remain ordinary binaries without a match cursor;
portable host range projection normalizes unaligned bytes separately.

`RegionSetBinaryInput` retains aligned byte input without a resident source
borrow. Inline input uses fixed storage; a leased window pins its exact
original backing and byte extent. Literal Area input follows the same checked
projection. The caller supplies its byte envelope; unaligned and unsupported
sources keep their original projection path. The carrier grants no heap or
term authority and remains readable after collection or source retirement.

Writable binaries have one descriptor-owned writer epoch. Append prepares
copy-on-write whenever backing is shared, even if capacity fits. A projected
slice retains the pinned immutable backing charge and cannot continue the
source writer. Borrowed literal leases cannot admit active or pinned writer
epochs. Final inline results retain no active writer epoch.

Append can seed a fresh writer from an immutable literal-area binary without
changing its source. A checked empty tail returns the exact qualified source
without allocating or charging a copy. A nonempty or private append copies
the exact visible bits into its new writer, trying the existing direct and
cold tail before complete-root growth. Match contexts do not enter this
literal-area path.

Prepared match values retain ordinary integers and positions inline; only a
cold boxed integer result carries a boxed arbitrary-precision payload. Binary
range coordinates still set the enum's minimum inline extent. This separates
cold numeric ownership from the common scalar scratch bank.

The young writer can construct a context over an immutable direct binary and
extract its remaining bits under the same exclusive owner loan. Small tails
copy through the inline writer; large tails retain the original lease seat and
generation without another binary owner. Writable, resource and literal backing
retain their existing admission authority. Collection traces the context source
edge, while extraction leaves the shared cursor unchanged.
An extracted window cohort over ordinary immutable Direct backing reuses that
writer and charges each window as an OTP SubBits object. Inline results copy
the visible bits, and larger results share the qualified lease generation.
The original cursor advances after the entire young tail commits. A capacity
miss rolls back the tail before ordinary preparation resumes.

Opaque match-context aliases share one checked cursor, as OTP requires.
Ordinary binaries report position zero and are not contexts. Evaluation and
fallible output preparation precede cursor commit; failure leaves position
unchanged. Source-free scalar outputs may leave a callback, but a borrowed
binary pointer cannot. Escaping recipes retain an immutable source snapshot.
A context over a literal-area binary retains the original area edge. Literal
release copies an inline source once and gives a leased source a nonsemantic
match view sharing the copied binary carrier with ordinary aliases.

Iodata projection rejects invalid grammar and active cycles while accepting
shared tails. Socket IOV projection accepts a flat proper prefix of whole-byte
binaries up to the host element limit, counts empty cells and checks the tail
at that limit. Its output contains initialized bytes and a tail marker, not a
borrowed term or a second backing owner.

## Identities and VM domains

`AtomIndex`, `Pid`, `Port`, `Ref` and `NodeName` wrap or re-export canonical
`erly-symbols` identities. Packed indices never replace canonical equality or
hashing. Local authority requires the exact `VmIdentityDomain`. Known-source
cross-VM values remain External even when their visible wire fields match.

External carriers retain canonical collision leases and receiving-VM node
membership without retaining a foreign VM. Name-keyed entries use
nonwrapping generation qualification and OTP's idle deletion delay; immediate
known-node visibility does not promise identical node-table collection timing.
The process-wide node/creation registry supplies collision identity, not a
VM's known-node inventory.

Naming, stop and bootstrap re-admission preserve the original membership on
refusal. Bootstrap re-admission reserves before activation; stop consumes that
reservation without fallible admission. Old leases retire outside transition
guards. Pending-node preparation reserves capacity without publishing a name;
commit publishes one pending lease and cancellation releases only that lease.
Connected leases carry a distinct controller serial, fencing displaced
connections. Pending transitions advance the OTP 24-bit connection ID. Exact
connection epochs qualify directory identity, entry generation and controller
serial rather than trusting the numeric connection ID alone.

Local funs retain their Internal domain anchor and defining captures. Fun
metadata and ETF output project the domain's write-once boot init identity;
closures created before OTP bring-up observe its later admission without a
new stored creator or executable lease. ETF validates and discards the external
wire creator as OTP does. Domains retain numeric identity fields, not a PID
or runtime lease. Callable metadata checks do not by themselves admit code
execution or a generation binding.

## Copying, literals and release

Message payload copying preserves the source fun carrier. A global export
remains a global literal, including after forwarding the received value; an
already copied external fun remains a charged heap shell. Ordinary token-label
copying converts a global export to a copied shell. The selected carrier governs
both the construction quantity used for strict fit and its copy-fee receipt,
matching OTP's literal shortcut before copying a boxed fun. Same-owner
conversion retains the original global-export payload word, and retains local
PID/Port words for either role because their BEAM values are immediate. Physical
cold metadata alone does not require a positive message-copy stock.

Selected-send detach can observe copy fees during its existing source discovery.
Node completion memoizes ordinary and literal-optimized subtotals; each incoming
edge adds its completed subtotal, so sharing does not undercharge a message.
Only fees saturate at the maximum send debit. Construction space and physical
work retain their independent checked bounds. Literal eligibility is provisional:
discovery retains original Area owners without admissions, and reserves empty
claim storage before publication. A final nonyielding publisher borrows that
storage to admit all sources, releases partial claims on refusal, and keeps
successful claims until the carrier enters ordered release inventory. Closed
admission invalidates the old observation and requires owning preparation.
The observation reports retained ownership from both its source Area list and
its reserved claim storage. Upper layers may discard completed fee metadata
inside a source loan only when both are empty; retained owners keep their
ordinary final-admission and postloan retirement boundary.

Owned selected-send preparation uses the same detach continuation. It admits
immutable Fragment and Store source edges one field or map allocation at a
time, then completes the ordinary and literal-optimized occurrence totals
through the existing discovery stack. Inputs remain in the session until
postlease cancellation. When an original Area is no longer eligible, the
existing writer and sealer produce owning output with that origin removed;
still-live origins keep their original source coordinates. The final result
preserves the paid role order, including immediate payloads and labels, while
only compound roots enter the physical output root group. An unrelated
collection updates the session publication identity without restarting its
immutable source, fee or output work. No Area admission spans a pending step.
A refused allocation does not promise a resumable discovery frontier. The
immutable session instead withdraws its unchanged original paid inputs without
allocation, retains all partial tables and output for postlease cancellation,
and starts a fresh bounded preparation on retry. A failed continuation cannot
publish a partial fee observation.

Ordinary graph copy preserves aliases. Incoming Message copy is a distinct
purpose: within qualified nonliteral graphs, repeated roots and child edges
expand per occurrence. The absence of an on-heap fit receipt still selects
Message purpose with Fragment placement. Preparation bounds occurrence extents
before a destination loan; refusal leaves both owners unchanged.
A fitting scalar tuple fills the shared cursor under the original lexical
owner loan. Its move-only copy loan retains that unpublished writer through
arrival admission. Commit publishes the complete tail once; dropping the loan,
a refused Fragment seat or a closed domain restores the initialized vacant
suffix, packed starts and exact physical Fragment extent. Fitting scalar-tuple
message copies return the ordinary root; other graph copies retain their
preadmitted output cohort. Work and placement are decided before the callback;
refusal remains possible until publication and rolls back the private writes.
Direct HAMT message writers bind occurrences by term-link ordinal. Raw head
and private bitmap controls do not occupy child ordinals in either fitting
tail preparation or complete-root replacement.

The qualified Message path includes cons/tuple graphs, normalized boxed
integers, finite floats, ordinary Ref/PID/Port leaves, generated recipes and
Store-map fields. Small maps publish Direct Flat children; large copied maps
use Direct HAMT nodes. Canonical identity leases remain unchanged.
Qualified literals share their original backing; ordinary runtime edges keep
occurrence copies. An admitted Area leaf contributes no copied words and keeps
its original public root and shared descriptor. An activated literal can reuse
that public root through the current source-qualified Area binding. The Area
leaf participates in the same on-heap fit decision without forcing Fragment placement. Source exports that
feed one Message recipe retain this purpose; independently exported trace
labels keep their separate `copy_struct` rules.
Fitting resident copies also preserve resource and magic-reference custody,
fun environments, native-record definitions and match-context source edges.
Binary windows keep their exact extent and writer epoch; each copied lease
occurrence retains its original backing independently. This does not qualify
every detached recipe or cross-owner literal admission. Legacy physically
Flat maps above the small-map limit retain their existing fallback.

The same-owner queue-mode transition expands its payload with literal-aware
Message purpose. Its optional label is copied independently with OTP's
`copy_struct` semantics: repeated occurrences expand and literal backing is
not reused.
Qualified payload literal leaves retain their original backing. A label rooted
in a retained literal area is copied through the area's checked object and
map readers, including its structured children. Activated direct literals
follow the same separate label copy purpose. A fitting copy measures each occurrence through the current source and writes
it through YoungCursor without graph-value or word-staging tables or a
complete-root scan. The source reader lends one field or scalar at a time;
no same-owner source projection survives a cursor mutation. Measurement uses
fixed inline continuations, reusing one along a list spine. Excessive compound
nesting declines this lexical attempt before writing. Output cohorts, copied
cold payloads and final Fragment custody retain their necessary allocations.
Both ordinary and private HAMT children use the shared typed field reader;
a same-owner payload may retain a checked private literal child, while a label
copies it into fresh private nodes. The copy loan owns the unpublished cursor
until commit or rollback, including zero-word singleton cohorts. Peer message copies
that encounter a literal Area or retained origin use detached delivery to
preserve source qualification across owners. A capacity miss retains
the expanded recipe privately, checks the original message roots against the
complete inventory, and stages the grown Fragment candidate before replacing
the owner. A failed stage leaves both the entry and owner unchanged.

Literal Areas qualify the exact activation, VM and original Fragment locus.
A checked Area binding preserves public subobject identity while its admission
and owner remain live. Detached values retain source-qualified provenance for
cross-owner import. An owning copy does not claim the original Area identity.

An import borrows a literal area only after acquiring its move-only admission
while the exact source is live. Closing new admissions does not revoke a claim
already acquired; a source observed as unpublished or retiring uses the
requested owning-copy purpose, and admission-counter overflow is a typed
failure. Every checked public object start in the area, including nested
boxed and cons values, keeps its original kind and offset through one cold
binding. Later imports into the same owner reuse that area's binding. A compact
source/slot index skips unrelated cold records. Its sorted coordinates retain
no Area payload or root authority; each hit still checks the current binding's
source identity. Fallible preparation admits index capacity with the original
owner allocator before infallible publication. Reused seats, rollback, Minor
withdrawal and moving drafts maintain the same index. Requested bytes include
its actual backing; an owner without Area bindings allocates none. Private
HAMT starts remain typed links and cannot escape as public roots. Term returns
the source claims in ordinary and fused import commits before retiring the
source carriers. Cross-crate qualification remains required: GC, Process and
Scheduler must retain those claims through mailbox or process-birth
publication. The module qualification keeps Arc identity and only a weak link
to the area. An admitted area binding supplies each public object's original
locus without a per-root resident provenance row. Ordinary detach records that
locus and retains the original area from its distinct detached backing, including
extracted interior objects. It never adds a strong backedge to the area's own
backing. Reimport acquires admission from the original area or owns a copy;
fresh persistent publication strips inherited provenance before creating its
area. Unclaimed process births check area liveness, while acquired claims
retain their permission to publish after admission closes.

Immutable module and supported persistent-value imports can retain borrowed
binary leases with zero process binary-vheap charge, independently of their
physical generation. A copied snapshot key remains normally charged even when
it shares backing with a borrowed value. Target release names the exact
binding and publication cell. Supported stopped release creates owned Old
leases after the target's Major; Minor credits only actual young promotions,
and Full recomputes usage. General map and native-containing release graphs
remain unqualified and use owning-copy imports.

Unread literal release preserves message shells, order and placement. Each
message's matching literal edges are imported in one owner transaction. A
refusal leaves that message's roots, carrier and allocation accounting
unchanged; earlier committed messages retain their roots and import accounting.
Residual checks inspect actual roots and allocated fields, including garbage,
while skipping immutable-origin bodies. Origin metadata alone cannot establish
completion.
For a retiring literal area, the original Message copy scans every allocation
in its attached Fragment receipt as well as the payload and label roots. The
checked field roles distinguish public values from private HAMT links. One
source-qualified copy cohort imports the matching edges, and its new Fragment extent is
prepared and attached to the same Message carrier before the owner swap. The
carrier receipt keeps each appended hfrag boundary and exact cold-slot
generation. Tail preparation reads the admitted generation from a reused
slot before minting that receipt; only fresh slots use the initial generation.
GC-need charges those components in order and stops at the first matching
component. Combined mailbox, collector-adapter and runtime qualification remains
required before
this selected area release is accepted as complete.
Ordinary alias-preserving imports capture joined Stores into Direct graphs,
and message imports materialize them. Resident point updates and relocation
operate on selected Direct and Area maps. Preserve bounded work, root refresh,
aliases and refusal. Unread graft preparation requires a Fresh Fragment target;
qualified Area bindings co-age with their target. Resident retired-literal
relocation retains its Major-then-Old purpose; unread Message copies keep
separate Fragment placement and their successful prefix on refusal.
Resource and MagicRef original-area census counts each shell once, independent
of payload identity and retained bytes; this leaf admission does not complete
the persistent literal-area carrier/release cut. Exported-fun area admission
and projection are covered; complete fun release graphs and original persistent
HAMT allocation census remain open.

## Semantic and physical accounting

Construction, live semantic occupancy, unique graph size, copied size and
physical allocation are separate quantities. None substitutes for another.
`allocation_words()` charges committed BEAM-semantic construction, not live
occupancy or physical cold-record capacity:

| Value | Semantic words |
| --- | --- |
| Cons | 2 |
| Nonempty tuple | 1 + arity |
| Empty tuple or normalized Small | 0 |
| Finite float | 2 |
| Normalized boxed integer | 1 + limbs |
| Ordinary identity | Canonical identity's `beam_heap_words` |
| Magic reference or Resource | 3 |
| Local fun | 2 + captures |
| Global export literal / copied external fun shell | 0 / 2 |
| Native record instance | 2 + fields |
| Empty / nonempty Flat map | 3 / 4 + 2 * pairs |
| Match context or subbinary | 5 |
| Heap binary through 64 bytes | 2 + ceil(bit_length / 64) |
| Refc binary above 64 bytes | 8 |

A synthetic match window contributes zero. Its original owned binary lease
or inline source remains reachable and contributes its ordinary charge. Direct
semantic observations count current slots by allocation age, rather than
cumulative construction. Young/old semantic limits and physical relocation
extents remain distinct.

`heap_word_observation()` and semantic young/old observations exclude complete
module-literal reachability, including cold descendants. Binary windows omit
private metadata; each reachable owned BinRef shell counts once, while borrowed
literal leases contribute no shell. The same semantic quantities govern
process inspection, collection sizing and incoming on-heap fit. Exclusive-root
subtraction must use those quantities rather than physical direct extents.

The committed observation is an O(1) stock of this existing census. Collection
publication reuses its exact marked totals; other replacement paths without
those totals seed the stock from the census. Fitting ordinary tails add the
shallow charge of their new Direct objects and cold records. A qualified Area
graft changes edges without changing allocation stock. The stock includes
normalized BigInts, finite Floats, Ref/PID/Port identities, MagicRef, Resource,
Fun, FlatMap, MatchContext, NativeRecord and owned BinaryLease shells. Direct
HAMT allocations use their semantic geometry. Borrowed literal leases, Area
bodies and synthetic match windows contribute no process semantic words. This
is not complete OTP heap accounting; the exact census remains available as the
test/debug oracle and fallback where an existing producer does not already
materialize exact occupancy.
ProcessHeap observations, old-full checks, slot pressure, and contiguous
on-heap fit use this same stock. Fragment-placed young words remain in
`young_words` and `young_fragment_words`, outside contiguous fit. Root-range
observations still trace ordinary and combined reachability and subtract their
exact difference; unread exclusivity is not estimated from per-message
receipts.

The retired-literal GC-need check derives its maximum semantic scan extent
from the complete root spans and all eligible owner allocations. The O(1)
ordinary stock cannot establish this ordered span maximum. If it exceeds
OTP's context bound, the check selects GC before a first-hit reference scan
or exception clear.
Otherwise the ordered scan reports complete span charges through its first
non-exception hit.

Fragment copy receipts retain the complete semantic allocation extent,
including normalized boxed numbers, magic-reference/resource shells and native
record instances. Mixed graphs that cannot use occurrence expansion still
charge those original copied allocations. This span quantity is distinct from
ordinary occupancy; GC-need validates it against the carrier's complete
allocation span, including allocations no longer reachable from its payload.

`erts_debug:flat_size/1` counts logical copied words, repeating shared edges and
including literals. The global empty tuple contributes zero. Map geometry joins
Store and resident routes as one logical head. `erts_debug:size_shared/1`
counts unique logical objects and excludes literals. Physical graph loci,
canonical Flat key tuples, shared BinRefs and HAMT allocation identities decide
sharing; equal values alone do not. Direct resident HAMTs use their checked
allocation locations, so path-copied nodes shared by two roots count once.
Private nodes borrowed from a literal area are validated at their bound offset
and excluded with the rest of that area. Retained Flat and HAMT sibling controls
check committed stock against the independent census through Minor and Full;
real runtime consumers preserve sibling leaves across literal release and
unread placement. External copied fun shells retain their
physical identity and two-word cost. Resource and magic shells count separately
from their payload allocation.

External funs retain instance-local route identity because OTP hashes an
instance-local export pointer. Flat maps and HAMTs use their qualified
physical representation for copied-word observation; nested HAMTs retain their
typed head, bitmap, collision and leaf costs. Portable hashing has its own
canonical algorithm and full compound-source contract.

Physical observation reports requested extents of the safe core, word/start
buffers, cold vector and separately retained payload allocations. It is not
allocator usable size, RSS or a complete VM total. Fragment lifecycle telemetry
excludes its inline shared backing shell and `Arc` allocation. Shared backing
counts once under its actual owner; visible binary length is not capacity.
Allocation-origin metadata follows new and imported owners through build,
resize, transfer and retirement without reclassifying imported bytes. Those
scopes do not certify complete VM memory-query coverage.

## Collection and remaining boundaries

Minor cold marking and forwarding use sorted slot cohorts with inline storage
for tiny Young sets. They do not allocate or initialize an Old-sized table.
When no attached direct Fragment is retained, the allocation planner borrows
the original marks without a second Young-sized copy. The first direct Old
reservation follows the selected Young capacity and promoted extent, without
a separate large minimum. Later in-place Minor collections keep every existing
Old address stable.

Minor and full-graph survivor totals and forwarding plans enumerate completed
exact-start marks instead of parsing dead allocation headers again. Full-graph
pricing preserves public/private marks and separate literal exclusions. Range
boundaries, retained spans and semantic stock stay checked; retained Fragment
allocations have their own marks even when unreachable from a payload root.
Unmarked dead allocations are reclaimed without inspecting their headers.
Moving collection retains checked source traversal, forwarding, candidate
layout validation and relocation fault boundaries for retained values. An independent second
trace of the complete candidate checks the writer's reachability and binary
stock in tests and debug builds. Ordinary release publication uses the checked
writer's marked facts instead of reconstructing that same graph again.

Minor collection preserves the source core and its existing Old direct and
cold storage. When the admitted Young capacity is unchanged and its final
physical live prefix leaves vacant space, it stages the complete Young image
and rewrites before committing into the original initialized buffer. When
Old capacity is also unchanged, this staging owns only the Young word/start
buffers and next publication metadata, without creating a temporary RegionSet
core or owner. Growth retains the initialized replacement destination. Both
forms use the same checked field and private-map rewrite authorities. A worker
may lend `RegionSetGcScratch` for cleared Young staging, mark and pending-trace
buffers, direct forwarding plans, promotion images and cold-slot patches. The
trace queue retains public-word and checked private-map work together, with
both parts empty between uses. Reuse keeps their original workspace allocator;
a warmed trace need not capture another allocator. These
buffers share a 256 KiB requested-backing limit between collections, charged as
workspace in the Other category. Oversized backing drops instead of entering
the cache; all cached vectors are empty. Deferred collection retains its own
original marks through suspension rather than lending worker storage across it. A fitting image is
copied into the original process buffers. Growing buffers remain allocated
through the process owner's original allocator and become its real heap.
Collection borrows its complete input root slice and prepares rewritten words
in the bounded workspace before publication. Commit updates the original root
carrier and clears the output vector for reuse. Only deferred admission needs
an owned frozen root copy. Direct callers retain a full validation pass, with
one fresh scan identity and one lazy checked source shared across its words.
A GC admission view owns its scan identity and checks it at the first word.
The identity cannot be replaced, and its source owner remains immutably
borrowed, so later words reuse that identity proof while retaining every
locus check. Callers supplying a new identity per word use individual admission.
The scratch retains no publication marker, cold payload or root authority. Obsolete
used words and starts become vacant; the unused suffix stays initialized. Publication and layout generations advance even when the Young
address is retained. A full Young prefix or a larger selected floor uses the
replacement path. Root rewrites, Young survivors and Young cold-slot updates
are prepared before committing. When the Old direct buffer has zero capacity but Old cold records exist, a needed first direct Old
reserve is prepared and installed in that same core. With nonzero Old capacity,
the physical direct extent satisfies `old_len + young_len <= old_capacity`;
this includes literal-excluded and Fragment words. Stopped growth keeps the
reserve when it fits and grows it geometrically at the existing replacement
boundary when it does not. This storage reservation does not change semantic
Minor/Major selection or heap debits.

Direct buffers initialize their vacant suffix when created. Checked tail
publication extends the live prefix without truncation, and live field updates
stay within it. Collection plans validate the live ranges and starts without
rescanning that private vacant suffix; stopped growth retains its separate
rewrite validation.

The ordinary Minor trace stops at qualified Old objects without projecting
their payloads. Unreachable Old garbage and its committed semantic occupancy
and binary-lease charges remain until Full or Hibernate reclaims them. Exact
arbitrary root-range and placement queries can require an Old graph trace for
exclusive attribution; those marks do not drive Minor forwarding or retirement.
Minor promotes prior young survivors while aging ordinary fresh allocations
into young survivors. Exact retained off-heap Fragment receipts instead keep
all their attached direct and cold allocations Fresh/Fragment, including
unreachable garbage and private map nodes. Their direct allocations occupy a
separate Young suffix. The collector uses its existing mark and forwarding
plan to rewrite their fields and prepare refreshed receipts before the owner
swap, preserving each original hfrag boundary and cold-slot generation. The
same semantic root selection supplies exclusive max-heap admission and heap
observation; ordinary aliases remain attributed to ordinary roots. Deferred
collection retains the selected marks and resumes with the same carrier
source. A coordinate-preserving append or growth keeps the layout generation;
relocation advances it with the refreshed receipts.

Dead Young cold slots become generation-qualified holes; Minor neither
compacts the cold directory nor moves Old cold records. Full and Hibernate
reset ordinary retained ages to young survivor, while attached Fragment
allocations remain Fresh/Fragment. Age changes publish only with the
successful replacement. Full preserves admitted young/cold capacity and
unused record reserve while releasing old-space capacity; Hibernate compacts
capacities to live lengths. Public logical heap limits do not measure those
physical capacities: a nonempty Full can select a smaller semantic heap while
retaining larger initialized backing. Exact-live heap shrink does not imply
shrinking VM-wide process-directory capacity or allocator residency. Fully dead
Full leaves the safe core. An exhausted typed tail still needs checked growth,
even when dead records freed descriptor seats. Fitting construction reuses those vacant seats. General policy-driven
reclamation of a large mostly vacant directory remains part of collection
sizing; tail reuse alone does not compact a prior peak.

The [native binary-call comparison](../perf/runs/native-binary-and-sibling-send-2026-11-12.md)
identifies full-directory vacancy reconstruction, cold-record retirement and
semantic scans as remaining storage construction and replacement costs.
Their removal must preserve literal attribution, descriptor generations,
relocation fault behavior and committed semantic stock.

Removing a logical map branch does not release its retained binary lease.
Collection releases that lease only when its owning object can be reclaimed;
Minor cannot reclaim an occupied Old map merely because it is unreachable. Nonmoving imported results add charges only for newly
admitted reachable descriptors; existing resident aliases preserve their
baseline. Borrowed literal leases and per-generation charges remain separate.

`RegionSetTermRef::visit_flat_map_exact_entries` and its stack-output projection
read small Direct and literal-area Flat maps in exact key order without scratch
allocation or cold-record admission. They share the semantic field authority
used by yielding snapshots and preserve paired boxed keys and values.

`RegionSetTermRef::visit_map_entries` visits direct and literal-area maps and
immutable Store-backed HAMT entries. Record options/updates and SCTP address
decoding use this surface. Preserve source-qualified ordering, arbitrary update
values and offending keys through their owner-import and postlease retirement
boundaries. Receive match-spec `MapLookup` still awaits its separate
source-boundary cut; the call-trace consumer retains its found value before
returning a boolean to ETS.

Resumable resident-map operations retain one source-role schedule table.
Direct and literal-area HAMTs keep a source-free physical cursor and its
current leaf checkpoint; canonical comparison lazily admits a checkpoint/key
index and sorts only its permutation.
Each active schedule owns its comparator, so comparing a map-valued key can
schedule another map without borrowing the outer comparator again. Physical
and canonical facets coexist when a lookup queries its own outer map.
The actual membership candidate task selects physical order; a role alone does
not select order. Scalar tasks and pending root needs retain the same selected
checkpoint. Direct and literal-area GetMapElements lookups hash the requested
key through the existing bounded semantic workspace and compare only its
actual route candidates. Compound candidate keys enter the existing resident
root bank before exact comparison; immediate keys need no child admission.
The source-free point receipt preserves collision progress, and final value
selection rederives that route from the current rooted map. Hash completion
and each rejected candidate release their admitted semantic-root suffix through
the existing holder bank. The next comparison requires the exact original
input prefix, including aliases, before reusing descendant roles. General MapMembership retains
physical pair ordinals for mutation consumers. Collection refresh requalifies
the original inventoried source role and publication receipt before projecting
checkpoints or routes.
No full-pair cache lives in a freshly opened semantic source. Synchronous full
map consumers use checked visitation; the bounded resource/buffer magic-field
probe retains its existing indexed projection.

Physical scaling work and unused preparation machinery belong to
[term preparation and ownership](../plans/term-preparation-and-ownership.md).
The Young-only Minor path retains exact generic attribution fallbacks. Complete
OTP geometry, combined runtime qualification and whole-runtime performance
recovery remain open.
The
[safe-owner comparison](../perf/runs/safe-region-owner-2026-10-21.md) records
physical costs and qualification; it does not establish recovery of the
original benchmark workloads.

## Verification

Owner and Fragment tests cover provenance, exact starts, malformed projection,
root rewriting, allocation refusal, publication rollback, copy identity,
collection modes and contained final release. Compile-fail UI tests enforce
private owner and nonescaping root/view boundaries. Semantic, property and
hash tests distinguish exact/equivalent relations, map populations, collision
routes and shared-object accounting. Real `.beam` differentials in runtime
crates establish observable pinned-OTP behavior.

Direct maintainer features keep distinct purposes: `map-census-consumer` runs
the ordinary construction workload; `collection-lease-observation` adds
allocation observation and enables `test-observability`; `jemalloc-provider`
selects the owning allocation provider. None selects another representation or
grants unsafe permission.

Use affected crate checks for the changed contract and follow the
[working loop](../process/loop.md) for integrated validation. Diagnostics under
`test-observability` establish route and physical-work evidence; ordinary
release performance requires matched consumer measurements. Neither test
mutation nor observation features enlarge the production ownership contract.
