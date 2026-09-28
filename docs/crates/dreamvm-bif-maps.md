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
