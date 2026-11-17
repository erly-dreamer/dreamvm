# dreamvm-bif-maps

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-bif-maps` registers the selected lexical `maps:*` BIF admissions.
Its bounded `maps:merge/2` continuation validates its map operands in OTP
argument order. Exact same-word operands and empty-map merges return the
original operand through the lexical argument authority, matching OTP's sharing
behavior. For nonempty Flat maps, the owner checks the left keys through the
bounded semantic workspace. A subset reuses the right map; equal key sets may
also replace its owned key tuple with the original literal tuple. The owner
retains and co-ages that literal binding before the field changes. Other
merges stream each through the existing association snapshot
service in representation order. Each source contains unique exact keys, so
merge needs no source-key sort before its canonical construction sort.
It drains each published association into retained row roots before advancing
the snapshot again, so the temporary association list never accumulates the
whole input map. It shares the canonical construction continuation: Map1 associations precede
Map2, so retained source ordinals select Map2's value for duplicate exact
keys. Snapshots, comparisons, list cursors, and result publication retain the
same root slab and retry contract as other construction purposes. Non-map
operands raise the exact `{badmap, Operand}` reason.

`maps:take/2` performs an exact resident query, then transfers its found
value and original operand roots into the existing point-delete holder.
Missing keys return `error`. The captured value remains an inventoried
semantic-prefix seat while deletion retries. The same complete inventory
builds `{Value, MapWithoutKey}` before ordinary destination publication;
non-map input raises `{badmap, Map}` through the lexical admission body.

`maps:from_list/1` and `maps:from_keys/2` retain the actual list argument in the existing yielding
root slab. It validates proper-list structure and exact pair arity before
publishing a map through the current canonical map service. Fresh key and
value seats retain source ordinals. A resumable bottom-up stable merge orders
those slab coordinates using the existing synchronous exact root comparator
and bounded row moves. Each comparison completes within the current immutable
owner borrow without retained semantic traversal state or traversal billing.
Its fallibly admitted scratch contains only root IDs. This avoids quadratic
insertion shifts for reverse or mixed input while keeping roots in their
original slab. Adjacent exact-key deduplication keeps the last value for
duplicate keys. `from_keys`
retains a fresh seat for its common value at each key, without synthesizing
input tuples. Preparation refusal retains the complete
cohort; successful publication consumes it once. Pair admission and coordinate
moves retain their outer slice bound. Comparison does not add public reductions;
existing read and construction billing remains unchanged.
The typed exact unique ascending qualification lets the same canonical
destination build skip synchronous graph comparisons. Above the Flat-map
limit, the same bounded producer hashes each unique resident key and publishes
a Direct HAMT through the ordinary heap-owned map writer. The fitting path
borrows local pins; growth rewrites the complete inventory before publication.
Existing unqualified callers retain their current source-order destination
preparation.

`maps:keys/1` and
`maps:values/1`. It has no owning `Term` map, callback table, or
scheduler. Applications use the loaded OTP `maps` module.

The lexical inventory is unconditional; the crate exposes no migration selector.

Large unordered incremental `erts_internal:map_next/3` walks actual Direct and
literal-area HAMT nodes by packed child rank. Each selected association enters
through the existing snapshot transaction. Only a full-hash collision terminal
needs retained-root exact-key sorting. Physical runs need no leaf rehash or
cached routing hash. Full `maps:keys/1` and `maps:values/1` enumeration of
Direct and literal-area HAMTs walks a reverse representation snapshot and
conses the requested field directly. Admitted private node producers establish
canonical routes and exact-key collision order; copies preserve that topology.
Public raw construction cannot mint private HAMT starts. This consumer needs no
whole-map association list, leaf rehash, or sorting buffer. Valid raw large
Flat maps retain their existing reconstruction. Small
enumeration reads paired exact-key fields through the term owner's bounded
Flat-map reader, including cursor preparation and path-zero map-next. Physical
key tuples remain available separately for sharing and merge operations.
Ordered/custom-key iteration uses the existing resident exact-key point
transaction for each admitted key. Direct and literal-area HAMTs rederive the
requested key's actual route after bounded hashing and compare only its
collision candidates. They do not enumerate the whole map for each key.
The owning `map_snapshot` consumer uses real committed BEAM builders and
traversals. Its separate original-root source-kind and collection laws qualify
physical representation without adding a map owner, cache or production
runtime dependency.

## Resident map boundary

The lexical inventory resolves `maps:get/2`, `put/3`, `update/3`, and
`remove/2`. The interpreter preempts a valid map operand and performs
the point query or mutation against rooted process-heap terms. The
`get/2` body raises OTP's `{badmap, Map}` for a non-map operand. A
valid map reaching a point-operation body is an invariant failure:
constructing an owning map from BIF arguments would lose the resident
root and bypass the map transaction.

`maps:keys/1` and `maps:values/1` classify the live map through
`NativeCall` and start the same purpose-owned continuation used by
`erts_internal:map_next/3`. Their seeds retain the actual map argument
and empty list seats. Small maps project an exact-key snapshot. Large Direct
and literal-area maps consume their canonical physical order; remaining large
sources reconstruct the same canonical route and collision order used by
`maps:to_list/1`. Key and value lists therefore retain
the same association order as that function. The map, association roots,
accumulator, and cursor stay in the existing root slab between slices.
No alternate map owner is constructed. Enumeration follows its own pinned
YCF authority: flat-map helpers have no body debit; the generated large-map
helpers consume one unit before each association body at 15 units per
reduction. Their nonrecursive generator mode adds no terminal-return unit. Private slices retain the current logical grant
and fractional units. At exhaustion the already-consumed body remains pending
across a true public trap, and only that trap reacquires a new grant.

Map representation, exact key ordering, point transactions, complete
root inventory, and list construction belong to `dreamvm-term`,
`dreamvm-gc`, the interpreter, and scheduler. This crate does not
inspect raw heap words or reproduce their algorithms.

The selected `erts_internal:map_next/3` producer serves the loaded OTP
`maps:iterator` and `maps:next` functions. Each invocation captures its original
reduction grant once and builds one logical batch across private resident
slices. A large unordered zero path admits at most the first 32 associations;
subsequent paths use the original grant at four reductions per nominal
association. A complete full-hash collision node may extend that allowance without
changing its original invoice. The canonical trie owner encodes the next
packed path in the same bounded scalar walk used to decode input paths.
Iterator tails retain `[Path | Map]`; list-mode continuation headers retain
`[Path, Map | Accumulator]`. Large unordered map-next keeps its original map
seat and transfers a separately retained slab seat into each selected-entry
snapshot. The terminal advance releases only that transferred seat; protocol
construction still has the original map seat. A refused open retains its
untransferred seat for retry. Cancellation retires the same wrapper inventory.

Ordered iterators admit only the current grant's prefix at 32 reductions per
key and retain the untouched original key-list tail. Their existing
semantic-pair workspace selects each admitted key directly from the original
map through the resident point transaction. The selected value installs under
the complete root inventory, while the original requested key supplies the
result tuple. Duplicate and custom key lists therefore preserve each input
key's identity without retaining or sorting the map's associations.
Missing keys beyond that prefix remain unexamined until a later invocation.
An improper admitted tail or a missing admitted key raises `badarg` without
publishing a partial result or charging successful traversal work. A partial
ordered result consumes the original logical grant; a final result clamps
its admitted-key debit to that grant. List mode
prepends the associations to the supplied list tail. All intermediate lists,
keys, values, and output tuples stay in the existing yielding root slab;
point selection and result construction retain their current atomic retry
contracts.

Small-map integer paths follow OTP's validation and whole-map result. Large
map paths decode packed child indices against the same map's canonical
DREAM trie geometry. Integer digits beyond the selected leaf are ignored;
negative small paths use OTP's unsigned immediate payload, while negative
bignum paths raise `badarg`. Stored HAMT routes use the term owner's checked
Direct or Area projection. Its source-free envelope retains selected terminal
coordinates and the next packed path, rather than a whole-map schedule. Collection requalifies those coordinates under the original
retained root. The selected collision member is applied after exact-key sorting
of the complete terminal. Key/value association
roots move together, and list traversal reverses both node and member order.
Physical Flat fallback obtains each retained key's hash through the existing
synchronous retained-root exact-hash reader, including nested Direct and
literal-Area maps.
Its row ordering shares the term owner's nibble route policy. Both paths use
retained-root total order after a complete hash tie. These readers borrow the
current owner for one call, retain no semantic traversal state, and preserve
typed local scratch allocation refusal. Comparisons and source-free row swaps
consume private slice work without public sorting reductions. Successful
map-next traversal invoices settle only after the
admitted output is ready; private yields neither settle nor refill the
logical grant. Enumeration billing has its separate keys/values authority.
The Flat fallback path scan examines one scalar coordinate per step. Terms stay
in their existing slab seats throughout route selection, collision ordering
and final construction. DREAM's internal routing hashes and default map
iteration order are VM-local; this does not promise OTP's private hash bits
or the same raw numeric path sequence across VM implementations.

Successful canonical stateless light-BIF tail calls pay their ordinary Return
debit once at shared dispatch completion, independently of map traversal
invoices. Private physical resumes and retained sentinel restoration do not
repeat that caller debit.

## Semantics and verification

The pinned OTP `maps` implementation is the behavior authority.
A non-map argument to the admitted access and enumeration functions
raises `{badmap, Map}`; `get/2` raises `{badkey, Key}` for a missing key
through the resident point-query terminal. `put/3` inserts or
replaces, `update/3` replaces only an existing key, and `remove/2`
returns the source map for a missing key. The source map remains
unchanged after mutation.

`tests/maps_advanced_diff.rs` drives committed real BEAM fixture
`maps_advanced_diff.beam` and compares portable ETF output with
results from the pinned OTP. The fixture exercises loaded `maps.beam`
behavior, including operations beyond this crate's current lexical
inventory. The direct `BifTable` tests and benchmark were tied to the
retired owning-term callback and have been removed. The generated
`tests/oracles/maps_oracle.toml` remains pinned OTP data for future
selected-runtime oracle wiring, not an active Rust BIF-table test.

The real `maps_yielding` fixture supplies the original million-entry map
argument from pinned OTP's `maps_SUITE` to the direct large-map ETF decode
and yielding scheduling differential regressions. OTP prepares and exports
that argument to test scratch; DREAM decodes the same bytes, runs
`maps:from_keys/2`, `maps:from_list/1`, `maps:keys/1`, and `maps:values/1`, and
asserts completion, fairness, paired yields, and co-scheduled tracer progress
against OTP under the same bounded execution budget. No large input data is
committed. This qualifies valid-input acceptance and completes large-operation
scheduling qualification.

Full-VM real BEAM probes in `crates/dreamvm/tests` cover point updates,
enumeration order, and sustained map churn. Keep differential
assertions on observable values and exception reasons, since OTP does
not specify the default enumeration sequence.

## Dependencies

`dreamvm-bif-traits` supplies the lexical call and terminal contracts;
`dreamvm-bif-macro` and `inventory` register the admitted MFAs;
`dreamvm-error` supplies the yielding continuation contract; and
`dreamvm-term` supplies typed resident term classification. The
interpreter and scheduler consume this crate but must not become its
dependencies.
