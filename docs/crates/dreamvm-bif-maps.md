# dreamvm-bif-maps

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-bif-maps` registers the selected lexical `maps:*` BIF admissions
and owns the bounded continuation for `maps:keys/1` and
`maps:values/1`. It has no owning `Term` map, callback table, or
scheduler. Applications use the loaded OTP `maps` module.

## Resident map boundary

The lexical inventory resolves `maps:get/2`, `put/3`, `update/3`, and
`remove/2`. The interpreter preempts a valid map operand and performs
the point query or mutation against rooted process-heap terms. The
`get/2` body raises OTP's `{badmap, Map}` for a non-map operand. A
valid map reaching a point-operation body is an invariant failure:
constructing an owning map from BIF arguments would lose the resident
root and bypass the map transaction.

`maps:keys/1` and `maps:values/1` classify the live map through
`NativeCall` and start one `YieldingBifStart`. The continuation seeds
the map root and an empty accumulator, opens a reverse representation
snapshot, and publishes the result in bounded slices through
`YieldingResumeContext`. It charges four reductions per committed
association. A scalar overlay prefix can commit up to 64 associations
in one owner admission; a non-scalar entry uses the ordinary
single-association path. Pending semantic work keeps the map,
accumulator, and cursor rooted across retries. The two functions share
one representation order, so their corresponding positions refer to
the same map association.

Map representation, exact key ordering, point transactions, complete
root inventory, and list construction belong to `dreamvm-term`,
`dreamvm-gc`, the interpreter, and scheduler. This crate does not
inspect raw heap words or reproduce their algorithms.

The selected `erts_internal:map_next/3` producer serves the loaded OTP
`maps:iterator` and `maps:next` functions. A zero path builds the complete
`{Key, Value, Next}` chain in bounded resident slices. Ordered iterators retain
their key list and use the existing bounded exact comparison to find each
association. An improper key list or a missing key raises `badarg`. List mode
prepends the associations to the supplied list tail. All intermediate lists,
keys, values, and output tuples stay in the existing yielding root slab;
snapshot advancement and result construction retain their current atomic
retry contracts.

Small-map integer paths follow OTP's validation and whole-map result. Large
map paths decode packed child indices against the same map's canonical
DREAM trie geometry. Integer digits beyond the selected leaf are ignored;
negative small paths use OTP's unsigned immediate payload, while negative
bignum paths raise `badarg`. The producer obtains each retained key's hash
through the existing bounded semantic workspace, including maps stored in a
flat descriptor. Row ordering shares the term owner's nibble route policy and
exact collision comparison. One source-free row moves per charged sorting
step, and the path scan examines one scalar coordinate per step. Terms stay
in their existing slab seats throughout hashing, ordering, path selection,
and final construction. DREAM's internal routing hashes and default map
iteration order are VM-local; this does not promise OTP's private hash bits
or the same raw numeric path sequence across VM implementations.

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
