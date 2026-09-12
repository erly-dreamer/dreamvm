# dreamvm-persistent-term

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate does

This crate implements OTP's `persistent_term` BIFs over a table owned by one
DREAM VM. Separate VMs never share persistent terms.

The supported surface matches the Erlang module shipped by the pinned OTP:

- `persistent_term:get/0` returns the stored key-value pairs;
- `persistent_term:get/1` returns a value or raises `badarg` when the key is
  absent;
- `persistent_term:get/2` returns a value or the supplied default;
- `persistent_term:put/2` stores a value and returns `ok`;
- `persistent_term:put_new/2` inserts an absent value, accepts the same existing
  value, and raises `badarg` for a different existing value;
- `persistent_term:erase/1` returns whether it removed a value; and
- `persistent_term:info/0` returns `count` and `memory` fields.

There is deliberately no `persistent_term:erase/0`. OTP does not export that
function. Rust tests that need an empty table construct an isolated table or use
the Rust-only reset helper instead of adding a BEAM-visible test convenience.

## Runtime design

The live interpreter routes these calls through `dispatch` with the current
VM's `PersistentTermTable`. In the default composition, the static BIF registry
also supplies MFA discovery and a fallback for direct dispatch without a VM
context. That fallback behaves like an empty table for reads and erases, and
returns `badarg` for writes because there is nowhere to retain them.

The selected term-boundary composition submits the same MFAs through
`dreamvm-bif-traits::BifRegistration`. Its higher-ranked callbacks carry no
owning `Term` array and do not fabricate a process-independent store. They fail
closed with `badarg` if a caller bypasses the live per-VM intercept. The live
interpreter intercept owns one generation-stamped resident request and holder
for each operation. It retains that request through bounded source detach,
snapshot, measurement, and result-import stages until a ready value or
`badarg` terminal is consumed at the original call instruction.

The default table uses sixteen `RwLock<HashMap<OffHeapTerm, OffHeapTerm>>`
shards selected by exact term hash. Point reads and writes lock only one shard,
so schedulers accessing different keys do not update one shared reader-count
cache line. The selected table holds one exclusive lock while it hashes and
semantically compares the candidate, prepares any immutable replacement Store
version, and publishes that version. Selected `put/2` and `put_new/2` receive
one ordered two-role cohort whose roles are key then value. A compound pair may
share its one Fragment backing because both roles entered and retire as the
same persistent-term lifetime unit. Ordinary Store mutations still require
independently replaceable key and value owners. The selected final assignment
performs no further semantic work. In both compositions `put_new/2` keeps its
compare and insert inside the same exclusive transaction. VM-wide default
operations acquire every shard in fixed order, preserving coherent `get/0`
and `info/0` snapshots and atomic test/reset erasure without lock-order cycles.

The selected interpreter detaches an operation-derived source cohort before a
point operation enters the table. `get/1`, `get/2`, and `erase/1` detach only
the key; the unused default for `get/2` remains in the process heap. Writes
detach key and value together, preserving their order and sharing. The detach
session is a named process root while it crosses scheduler slots or collection,
and collection refreshes its publication-relative receipts before work
continues. No table mutation occurs until the complete cohort and a
prevalidated result target are ready. A successful Store publication is
followed only by infallible process-result publication.

The Rust-only `put_if_changed` operation supports idempotent VM bootstrap
seeds. It compares with exact BEAM equality and publishes only when the key is
absent or its value differs. The selected form returns both candidate owners on
failure and leaves the current immutable version untouched. Its one exclusive
lock covers comparison, replacement preparation, and publication rather than
only the final version swap.

In the default composition, reads clone the stored value before returning it.
That is different from OTP's shared literal-area representation, but it keeps
ownership simple and safe: a process cannot retain a pointer into storage that
a later write reclaims. A selected lookup instead projects an independently
owned `OwnedTerm` from a retained immutable Store version before releasing that
version. Selected `get/0` and `info/0` retain a version-bound cursor in the
resident holder, perform bounded work, and import the completed result through
the caller's complete process root inventory.

The default BIF implementation uses process-wide cached immediate atoms for the
`ok`, `true`, and `false` results from point writes and erases. Repeated default
operations therefore do not re-enter the atom registry or update an
`erly_symbols::Atom` reference count.

The default `get/0` implementation constructs each returned `{Key, Value}` pair
directly in inline tuple storage. Its per-entry allocations are the tuple box
and result-list cons, with no temporary element vector.

The default `info/0` implementation walks term structure with a bounded inline
worklist. Immediate and shallow keys and values require no traversal
allocation; deep or wide terms spill to heap storage while preserving
iterative, stack-safe accounting. It clones detached roots into a small inline
snapshot while holding all shard read locks, then releases the locks before
walking those roots. Writers are blocked only for the shallow coherent
snapshot, not for term-depth-dependent accounting.

`get/0` and `info/0` report one raw reduction for each entry they inspect. The
interpreter applies the active scheduling multiplier. Default/provider point
operations report no extra work beyond ordinary BIF dispatch. Selected
detachment and materialization work is charged separately.

The registrations classify their reduction charge owner as
`RuntimeIntercept`. The default `dreamvm::build_bif_table` extension path keeps
that cold metadata during aggregation. The selected inventory carries the same
metadata directly. In both compositions, the live intercept remains the only
component that performs runtime accounting.

## Compatibility details

- Missing `get/1` keys raise bare `badarg`, matching
  `erl_bif_persistent.c::get_1`.
- `put_new/2` keeps its compare-and-insert decision in one exclusive
  transaction: a key-shard lock in the default composition and the
  version-publication lock in the selected composition. Its equality check uses
  exact BEAM equality (`=:=`).
- Selected `put/2` and `put_new/2` preserve the key and value as one ordered
  lifetime cohort. A failed preparation returns that exact cohort and leaves
  the current immutable Store version unchanged.
- Rust bootstrap `put_if_changed` keeps its compare-and-replace decision in the
  corresponding exclusive transaction and skips an exactly equal replacement.
- `get/0` returns a proper list; callers must not depend on table iteration
  order.
- `info/0` reports an estimated memory size based on stored term shapes and
  entry overhead. Exact bytes intentionally differ because DREAM and C BEAM use
  different term layouts.

## Deferred work

OTP makes reads cheap by sharing terms from a literal area, then pays for
writes by coordinating reclamation with process heaps. The selected
composition already retains immutable Store and Fragment ownership and imports
read results into the caller's process heap. The default composition continues
to clone reads from its sharded table. Changing either representation is a
separate performance decision and must preserve the same per-VM and
transactional behavior.

A lock-free snapshot or hazard-pointer table is likewise a separate performance
change, not a semantic requirement. Measure contention and value-copy cost
before replacing the sharded table. Any new representation must preserve
per-VM isolation and the existing observable behavior.

## Testing

- `tests/oracle.rs` covers all seven BIFs, error classes, empty-context
  fallbacks, per-table isolation, and operation-reported reductions.
- `tests/get_all_allocations.rs` pins `get/0` to its snapshot vector, tuple box,
  and result-list cons allocations.
- `tests/info_allocations.rs` pins immediate-term memory accounting to zero
  traversal allocations.
- `benches/read_contention.rs` keeps reader threads alive across iterations and
  compares the real table with the former single-lock shape. On the loaded
  development host, matched sixteen-reader runs put the sharded table between
  30 and 72 percent below the legacy arm in wall time. Treat those percentages
  as directional, load-qualified evidence; rerun the benchmark for a target
  machine rather than carrying the wall values across hosts.
- `tests/oracles/persistent_term_oracle.toml` carries the pinned-OTP value and
  exception oracle. Run `cargo xtask gen-persistent-term-oracle` after an OTP
  bump and review the diff.
- `selected_persistent_term_hybrid_detach` executes the selected resident
  holder against a pinned-OTP fixture. It covers shared Hybrid key-value
  detachment, collection before publication, the point operations, snapshots,
  measurement, and exact final results.
- Phoenix, telemetry, and ordinary OTP modules exercise the table through the
  full interpreter during workspace and acceptance tests.

## Dependencies

- `dreamvm-term` supplies keys and values.
- `dreamvm-error` supplies native outcomes and BEAM exceptions.
- `dreamvm-bif-traits` and `dreamvm-bif-macro` supply BIF registration and
  dispatch.
- `erly-symbols` supplies canonical atoms.
- `dreamvm-test-harness`, Serde, and TOML are test-only oracle support.
