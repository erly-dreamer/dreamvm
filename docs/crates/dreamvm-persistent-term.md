# dreamvm-persistent-term

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

One `PersistentTermTable` belongs to one DREAM VM. It exposes the pinned OTP
`persistent_term` operations: `get/0,1,2`, `put/2`,
`put_new/2`, `erase/1`, and `info/0`. There is no BEAM `erase/0`.

## Ownership and publication

One immutable `ResidentPersistentTermStoreVersion` sits behind the table's
`RwLock`. Mutations validate and compare the original candidate under the
exclusive lock, prepare a replacement, then publish through one infallible
assignment. Equal puts preserve the existing entry and its value identity;
`put_new/2` makes its equality and insertion decision in that transaction.
Failure returns the original key/value roles without changing publication.
Rust `put_if_changed` shares that operation and reports whether it changed.

Readers capture a coherent immutable version under the read lock, then
traverse it and retire their query inputs after unlocking. That capture is the
linearization point for point lookup, snapshot and `info/0` cursors. Mutation
inputs that are not consumed, removed query keys and the previous version
also retire outside the table guard. The Store's consuming visitor contains
each key/value destructor independently, including during hostile cleanup.

Writes use one ordered key/value cohort, allowing sharing within the actual
stored pair. The BEAM write owner selects OTP's `copy_literals=1` before
starting its detach session. Direct graph discovery and final copying/sealing
still run synchronously without a scheduler work budget. For the supported
complete graphs below, the same
traversal preserves runtime aliases but copies each module or global literal
occurrence flat, including its binary headers.
New binding provenance supersedes inherited origins. Equal puts retain the
original binding and source. Rust mutation entry points retain their
independent-input contract for ordinary raw Fragment roots. Actual immutable
persistent-value sources are copy-qualified inputs, even while their original
binding remains shared. They pass through the same pair copier before a new
Entry can retain them; neither source reference counts nor snapshot retirement
confer independent ownership.

The table and each immutable version retain the caller's actual
`FragmentVmDomain` publication capability. Runtime construction obtains it
from the existing Term owner. Standalone construction accepts that capability
explicitly; VM identity alone cannot authorize new Fragment publication.
Neither table versions nor copies retain a scheduler lease. Closing the
original owner closes writes, including versions prepared by `erase_all`,
without invalidating retained source reads. A closed source domain can be
copied into an open destination in the same VM.

Each compound table value retains its actual Fragment in one binding owner.
Versions share this owner, rather than infer semantic identity from a shared
Store, Fragment or binary payload. Point results and snapshot values retain
that source through the original `OwnedTerm` batch. Snapshot keys retain
ordinary copy purpose even when they share physical backing with the value.
The existing batch installer consumes both roles without a second writer.

A binding and its installed origins share one publication cell. It contains
one immutable complete-area selection and a one-way Published-to-Retired
state, with no term or user destructor. Reading eligibility under a heap or
directory loan therefore cannot last-drop a value. The additional allocation
per compound binding contributes to the table's retained-byte estimate.
Physical Fragment counts remain truthful, while independent admission also
checks logical aliases of the binding owner. Weak and Arc lifetime never
select eligibility, collection age or binary credit.

Standalone Rust tables have no process-release queue. Successful mutations
still retire eligibility and return removed owners for off-lock cleanup.
The scheduler Environment explicitly owns runtime dispatch. Its final owner
closes resident graphs and ingress before disabling and draining the table's
queue; Environment drop repeats that idempotent cleanup. Retained snapshots
and table handles preserve physical storage without prolonging runtime work.

## Global value lifetime

Borrowing is selected once from the complete sealed key/value graph before a
new binding publishes. Supported graphs contain tuples, cons
cells, numeric values, ordinary and magic references, resources, PIDs, Ports,
binary windows, maps and immediates. Internal PID and Port records retain
their zero-word immediate semantics and acquire no literal origin. The cached area includes the actual
pair and source-qualified objects; shared binary windows count each original
BinRef carrier once, independently of shared payload bytes; map entries and
nested stores are traversed once with duplicate stores deduped.

Canonical empty tuples are zero-storage leaves. An empty table value remains
inline and needs no binding release epoch.

Resource and magic-reference shells contribute three semantic words per
original source locus, independently of shared payload ownership. A native
record or fun anywhere in either key or value selects ordinary
owning copies for the whole binding.
They emit no borrow origins or literal-release task, and no partial or
zero area authorizes OLD reservation. Direct table-value qualification masks
older inherited origins even when the binding is copied-only or retired.

For eligible bindings, repeated point lookups retain the original value.
`get/0` allocates fresh list/pair containers and copies keys while retaining
those same values. A snapshot selects one coherent COW version; it need not
hold OTP's internal update lock through construction. If it selects the same
stored entry as an earlier lookup, release preserves their aliases together.

Replacement and erase prepare queue storage before publication, mark the
removed binding retired, then capture one live-address cohort. EQ and refused
mutations leave eligibility and the queue unchanged. One original cursor
attempts a captured target per dispatcher pass and advances only with actual
ingress acceptance or proven absence, before wake handling. The table source
retires off-lock after fanout; each accepted target retains its own source.

Target release uses the existing rootless internal system-task owner. Before
marking, it may wait once for the exact original persistent-term request
generation to publish or terminate. Later calls cannot renew that dependency.
The original continuation and capacity collection remain runnable while that
wait is unmarked. A retained marked GC freezes its original source, so release
defers without changing attribution underneath those marks.

Unread messages keep their own copy purpose. Direct literal roots copy in both
queue-data modes. Fragment-placed shells graft private copies of the selected
retired edges, including nested binary headers, while preserving unrelated
published and module origins. Resident shells remain for ordinary Major.
A refused later edge can retain a safe prefix; complete roots and post holders
refresh on that terminal before retry. This copy incurs no collection debit;
each accepted Message append settles its original binary import receipt.
Demanded observations use actual Inbox-exclusive root marks; physical Fragment
storage contributes to memory without a separate counter.

After unread copying, complete roots and every allocated ordinary object's
fields select whether resident references need Major. This includes garbage
heap fields but excludes immutable backing bodies; hidden origin metadata
alone never selects collection. Processes with no remaining references finish
without an invented collection. Referenced BEAM, Rust-host and lasting
Taskless mailbox targets complete one ordinary Major, then copy matching
resident objects into OLD through the same complete-root relocation owner.
Other origins and runtime aliases remain intact. OLD reservation uses the
cached complete original area, including objects no longer reachable from
that target, and publishes only after the physical copy commits. Allocation
refusal retains the original post-Major edge; the existing maximum-heap policy
separately reports or terminates.

Rust-host and Taskless Major/Copy progress stays in the same accepted front.
For Rust-host targets, preexisting selected receive, send and exit settlements
finish before Major. After Major, ordinary heap and root mutation is refused;
the same release service and terminal retirement retain their original access.
Allocation retry does not collect again.
Startup activation and gate release progress independently of the callback
veto. VM-global native release is a BEAM-composition path: native-only kernels
have no installed persistent-term table or release producer.

Physical OLD BinRef placement does not immediately credit binary vheap. The
retained tuple/binary control keeps zero credit through release and Minor;
Full then reports the retained payload in young usage. Unreachable borrowed
custody still retires in ordinary collection. Source-cell expiry never changes
that policy.

Final import captures each source cell's eligibility once per destination
attempt. Refusal discards those invocation-local carriers; retry reconstructs
them from the original owned roles and observes current eligibility. Target
heap publication is serialized by the original resident loan, so release
cannot pass a prepared copy before its Inbox roots publish. Routed arrivals
retain owned input until that target import. A retired source imports as a
copy rather than resurrect borrowing after the target's release.

Private BEAM births check the actual reachable argument cohort under the same
live-directory shard lock used by the release snapshot. A birth that wins is
captured; one that loses refreshes the original private heap from that cohort
and retries with newly detached roots. Selected pending spawns publish their
finite intent before imports and use the same final import rule. No arbitrary
Rust result lifetime or source strong count blocks release. Normal, fatal and
abandoned task/transfer retirement independently contains key/value cleanup
at the original post-loan owner boundary.

## Runtime integration

Every Cargo composition uses this table authority. The crate has no heap
migration feature or alternate callback and Store implementation.

The interpreter owns the resident request holder and complete process root
inventory. Bounded `get/1` and `get/2` reads borrow the current table version
in-slot when key hashing/comparison fits the inline budget and the matched
entry is inline, already bound in the caller segment, or absent under `get/2`.
Unbound compound entries, `get/1` misses, and oversized buckets fall back to
the holder, which detaches only the key for `get/1`, `get/2`, and `erase/1`, leaving
the `get/2` default in the caller heap. Writes detach key and value together.
A request remains retained across detach-session progress, lookup, snapshot,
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

Retained-value differentials cover replacement and erase, complete values,
preserved aliases and the original binary-accounting transitions. The unread
tuple/binary controls cover both queue modes, direct literal roots, nested
binary occurrences, unrelated literal aliases and complete GC-info streams.
They keep the pinned OTP expectations and original engine bounds. The native
and lasting Taskless runtime-mailbox owning laws cover the same accepted
front, one completed Major, copy-admission refusal and retry, complete retained
values and fatal cleanup.

The Store unit tests cover per-VM isolation and concurrent `put_new` and
`put_if_changed` publication. The real-BEAM
`selected_persistent_term_hybrid_detach` fixture covers shared Hybrid
key-value detachment, collection before publication, point operations,
snapshots, measurement, and exact results. The pinned OTP oracle data remains
under `tests/oracles/` for provenance. The `resource_table_diagnostics` real
BEAM fixture compares raw-file table diagnostics with pinned OTP and checks
that the descriptor remains usable before and after table removal.

## Dependencies

`dreamvm-term` owns the resident Store version and transfer values.
`dreamvm-bif-traits` and `dreamvm-error` provide lexical registration,
terminal, and cost metadata. `inventory` collects the BIF rows.
