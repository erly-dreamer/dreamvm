# dreamvm-persistent-term

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

One `PersistentTermTable` belongs to one DREAM VM. Its seven BEAM operations
match the pinned OTP `persistent_term` module: `get/0,1,2`, `put/2`,
`put_new/2`, `erase/1`, and `info/0`. There is no BEAM `erase/0`.

## Ownership and publication

The table retains one immutable `ResidentPersistentTermStoreVersion` behind an
`RwLock`. A point operation holds the exclusive lock while it hashes and
compares the candidate, prepares the replacement version, and publishes it.
Publication is an infallible final assignment. `put_new/2` therefore makes its
exact-equality and insertion decision in one transaction. A failed
preparation returns the original owned key and value without changing the
current version. Ordinary puts preserve the original immutable entry when the
candidate value is exactly equal, matching OTP's persistent-term EQ check.
Rust bootstrap `put_if_changed` uses the same transaction and also reports
whether it published a replacement.

`put/2` and `put_new/2` receive one ordered two-role cohort, key then value.
The roles may share one Fragment backing because they enter and retire as a
single persistent-term lifetime unit. Other mutations use independently
replaceable owners. Readers clone a current version under the lock, then
project an independently owned `OwnedTerm` after releasing it. Snapshot and
`info/0` cursors likewise retain one coherent version for bounded work.
Separate VM identity domains cannot share table publication.

Compound lookup results currently lose their persistent literal-area
provenance when the interpreter imports the returned `OwnedTerm`. Repeated
lookups can produce distinct map and binary headers and charge the binary to
the caller's heap. OTP returns the original table-owned value directly.
Preserving that immutable origin through process import remains unfinished;
the fresh list and pair containers of `get/0` must remain distinct from their
table-owned values. See the [parity register](../reference/otp-parity-gaps.md).

Every Cargo composition uses this table authority. The crate has no heap
migration feature or alternate callback and Store implementation.

The interpreter owns the resident request holder and complete process root
inventory. It detaches only the key for `get/1`, `get/2`, and `erase/1`, leaving
the `get/2` default in the caller heap. Writes detach key and value together.
A request remains retained across bounded detach, lookup, snapshot,
measurement, and result import until the original call instruction consumes
its terminal. No table mutation begins until the source cohort and result
target are prepared; process result publication after Store commit is
infallible.

`dispatch` contributes lexical `BifRegistration` entries for MFA resolution.
They fail closed with `badarg` if a call bypasses the per-VM interpreter
intercept. There is no process-independent fallback store or owning `Term`
callback. The live intercept alone performs runtime reduction accounting.
`get/0` and `info/0` charge one raw reduction per inspected entry;
point operations have no additional observed work beyond normal BIF dispatch.

## Compatibility

- A missing `get/1` key raises bare `badarg`; `get/2` returns its default.
- `put_new/2` accepts an existing exactly equal value and raises `badarg` for
  a different existing value.
- `get/0` returns a proper list with unspecified pair order.
- `info/0` reports `count` and an estimated `memory` footprint. Exact bytes
  differ because DREAM and C BEAM have different term layouts. Resources
  contribute their retained term shell and erased handle, not the unknown
  native payload allocation. Measurement observes the joined resource owner
  without closing it, scans binary contents with the existing bounded work
  charges, and does not publish MagicRef recovery edges.

## Evidence

The Store unit tests cover per-VM isolation and concurrent `put_new` and
`put_if_changed` publication. The real-BEAM
`selected_persistent_term_hybrid_detach` fixture covers shared Hybrid
key-value detachment, collection before publication, point operations,
snapshots, measurement, and exact results. The pinned OTP oracle data remains
under `tests/oracles/` for provenance. The `resource_table_diagnostics` real
BEAM fixture compares raw-file table diagnostics with pinned OTP and checks
that the descriptor remains usable before and after table removal. The retired owning-term allocation
benchmarks and direct-dispatch tests have been removed with their runtime
path.

## Dependencies

`dreamvm-term` owns the resident Store version and transfer values.
`dreamvm-bif-traits` and `dreamvm-error` provide lexical registration,
terminal, and cost metadata. `inventory` collects the BIF rows.
