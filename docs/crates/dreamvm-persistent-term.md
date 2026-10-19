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

Standalone Rust tables have no dispatcher or process-release queue. Successful
mutations still retire the old binding's borrowing eligibility, then retire
their removed source outside the table lock. Existing snapshots and lookup
results retain physical ownership. The scheduler environment explicitly owns
the runtime table instead. Its final scheduler owner drains the remaining
release queue only after every resident graph and ingress has closed, with
Environment drop providing the same fail-safe. A separately retained table
then continues as standalone storage; Arc counts never select this boundary.

Each compound table value retains one binding owner around its actual Fragment.
Immutable versions share that binding without treating a shared Fragment or
Store allocation as the semantic value identity. Independent map admission
rejects an aliased binding as well as an aliased physical Fragment; key roots
retain their ordinary copy purpose. The binding payload contributes to the
table's known retained byte estimate independently of Fragment deduplication.

`put/2` and `put_new/2` receive one ordered two-role cohort, key then value.
The roles may share one Fragment backing because they enter and retire as a
single persistent-term lifetime unit. Other mutations use independently
replaceable owners. Readers clone a current version under the lock, then
project an independently owned `OwnedTerm` after releasing it. Snapshot and
`info/0` cursors likewise retain one coherent version for bounded work.
Separate VM identity domains cannot share table publication.

Point results and snapshot values retain the original table-value source
through `OwnedTerm` and the existing import batch. Snapshot keys retain ordinary
copy purpose. Source grouping therefore uses both exact backing and value
qualification; physical key/value sharing cannot make a key globally borrowed.
The same batch transaction installs prepared cohorts, preserving original
single-backing validation and source retirement. Resident immutable-origin
metadata distinguishes module qualification from the table binding's shared
publication cell. The source and its origins use that same cell for identity
and its one-way Published-to-Retired transition. A cell retains no term or user
destructor, so checking eligibility under a heap or directory loan needs no
upgrade of a whole-value owner. This costs one additional allocation per
compound binding and leaves the original value and Fragment custody unchanged.
Cell lifetime does not change resident attribution or object age.

Mutation input roles remain separate from read capabilities. Equal puts may
compare a retained lookup and preserve the existing value. A real mutation
requires the original independently detached key/value cohort; borrowed lookup
inputs are refused unchanged even after their last old table version retires.
The BEAM write path already supplies that detached cohort. OTP's new literal
area forces copying of the entire key/value pair with `copy_literals=1`, so a
new binding must supersede inherited origin evidence and snapshot keys must
retain their ordinary copied role. Those original BEAM combinations remain
part of the result/release qualification.

The compound global-map identity and accounting controls remain unqualified.
Opaque Store children, forced key copying with inherited literal metadata,
late admissions and the actual retired-value release consumer still need their
original joins. The fresh list and pair containers of `get/0` remain distinct
from table-owned values. See the [parity register](../reference/otp-parity-gaps.md).

## Global value lifetime

OTP's `erl_bif_persistent.c` returns the original value for point lookup.
`get/0` copies each key and allocates fresh pair and list containers, while
retaining the original value. Its trap holds update permission until result
construction finishes. A snapshot that selects the same stored entry must
retain that entry's value identity, including aliases already held by its
caller. Retirement must not split those aliases. DREAM captures one coherent
immutable version under the table lock; that capture is its snapshot
linearization point, even if a later mutation finishes before snapshot
construction. The release operation still needs a cutoff at the original
result's rooted publication, not merely continued physical Fragment ownership.

An equal put or unrelated table mutation retains the original value source.
Replacement or erase ends that binding's publication, but does not make its
physical backing immediately disposable. In OTP, `delete_tuple` queues a
compound value's literal area for release. A release continuation must retain
that source until its actual target operations finish. Queue ownership cannot
also serve as evidence that the binding remains published, and weak-owner
expiry cannot silently change resident heap charges or object age.

The current publication transaction reserves retirement storage before changing
the table. A successful replacement retains the original removed key and value
source, marks that binding retired, and queues it under the same table lock.
Equal puts and rejected mutations leave the binding and queue unchanged. Old
snapshots and lookup results keep their exact physical source even after that
one-way eligibility change. The finite per-target release consumer and late
admission cutoff are still unfinished; queue custody alone does not migrate
resident objects or change their charges.

The retired queue captures one live-address cohort after that eligibility
change. Its target cursor stays with the original source under the same table
lock. Carrier refusal leaves the current target selected; actual ingress
publication advances it before wake handling can fail. Completed fanout returns
the table's source for retirement outside the lock, while accepted target
requests retain their own original source custody. Target release execution and
its late-admission fence remain unfinished.

Taskless and Rust-host targets with no installed reference complete the same
accepted release under their exclusive resident owner, then retire the original
key and value after restoring membership. Their original Service observation
owns progress; no collection or completed-GC debit is invented for this case.
Native targets with references retain their request for the actual copy owner.

The target request enters the existing accepted internal system-task owner,
alongside code checks. Before marking it may retain the exact original
persistent-term call generation once, letting that call install its result
roots and consume its terminal. Its dependency cannot silently switch to a
later call. The private dispatcher now advances that original cursor through
the selected rootless signal publication. Acceptance ends the table loan
before reconciliation or wakes. Actual installed origin records select whether
a Major is needed; processes without references do not receive an invented
collection. The original parked GC seat retains the source through Major and
complete-root selective OLD relocation without another completed-GC debit or
immediate binary credit. Its retained allocation receipt sizes OLD from the
complete original key/value area, including the enclosing pair and objects the
target no longer reaches. Original Fragment identity and object coordinates
preserve sharing before scalar projection. Capacity publishes only after the
physical copy commits; an exceeded limit retains the original post-Major max
edge before refusal or a non-killing copy.

Each real new binding selects its borrowing capability from both the complete
sealed key/value area and the graph families supported by literal copying.
This decision precedes publication. The same publication cell retains
that immutable area alongside its one-way retirement state. Equality reuses
the original selection; lookup and release do not recompute it. Final import
captures borrowing once per original binding for that destination attempt,
including detached descendants. Failure retires those invocation-local copy
sources, so the next attempt observes current eligibility again.

Borrowing supports nonempty tuples, cons cells, ordinary numeric and identity
scalars, and binary windows. Shared source windows count five SubBits words
per window and three BinRef words once per original carrier, independently of
payload ownership. A binding containing an empty tuple, map, native record,
fun, resource or magic reference anywhere in its key or value keeps ordinary
owning-copy imports for the whole binding and never queues literal collection.
These families lack complete source-area or literal-copy qualification.
The table-value role still masks inherited module or global origins, so this
fallback cannot restore an older borrow through its backing. These values
remain accepted, with their existing global identity/accounting gap. No partial
or zero area authorizes a reservation. Unread-message purpose and the late
private-birth cutoff also remain unfinished; the partial runtime join does not
qualify borrowing for publication.

Each dispatcher pass attempts one captured target or retires one completed
table source. The same cursor remains retry authority. Normal and fatal target
retirement withdraw each literal source's key and value at the original
post-loan resident-body boundary. Abandoned task and owner-transfer metadata
retain independent contained retirement for those roles as well.

The target operations have distinct copy purposes. `handle_cla` in
`erl_proc_sig_queue.c` processes unread messages before the literal-copy signal
and copies their retained literal objects into each message's own heap
fragment. `erts_garbage_collect_literals` in `erl_gc.c` first performs an
ordinary major collection, then copies retained resident literal objects into
the old heap. An ordinary remote full collection is not this release operation.
The same complete roots, source identity and binary leases must survive the
transition, including refusal and process termination.

Physical OLD placement does not immediately credit OTP's binary-vheap counters.
The retained tuple/binary release control observes OLD occupancy while both
counters remain zero; an explicit Minor preserves those counters, then Full
reports the retained payload in young usage. The release owner must preserve
that policy timing separately from the actual local BinRef custody.

Publication ordering must prevent a borrowed reference from arriving after its
target has completed release. The selected message commit already lends its
predicate under the exact ingress mutex or owner-local resident loan. Checking
retirement there can order publication with the release request; checking
before acquiring that loan cannot. A retired source needs actual copied
message storage before a later publication. Target heap installation is
serialized by its exclusive owner, including any retained marked collection.
Release must defer behind that collection rather than changing its attribution.

Selected BEAM spawn publishes its pending intent before importing arguments,
so the release pass can encounter that live pending owner. Direct entry instead
imports into a private heap before PID publication. That finite birth needs a
publication recheck or permit joined to the actual directory commit, rather
than a lifetime guard attached to an arbitrary detached result. A target-side
result dependency must name the original request generation once and allow it
to publish or terminate before collection marking. Rechecking whichever later
request is active could starve release. The release consumer and these result
and late-admission joins remain unfinished.

## Runtime integration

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
