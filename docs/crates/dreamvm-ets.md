# dreamvm-ets

Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

`dreamvm-ets` implements Erlang Term Storage for a DREAM VM. It owns table
semantics, the node-local table directory, ETS match specifications, table
snapshot I/O, and the context-bearing dispatch tables used by the interpreter.

The compatibility target is the pinned OTP release. ETS is not a similar
Rust collection API: BEAM code must observe OTP table types, access checks,
ownership, error causes, match-spec behavior, and term-copying rules.

## Responsibilities

This crate provides:

- the four ETS table types: `set`, `ordered_set`, `bag`, and `duplicate_bag`;
- `public`, `protected`, and `private` access control;
- named and anonymous table identity;
- owner, heir, `give_away`, and owner-exit behavior;
- the `ets:*` BIF implementations and dispatch registries;
- the match-spec compiler and evaluator used by ETS and tracing;
- `tab2file` and `file2tab` snapshot support; and
- table metadata for VM introspection and crash dumps.

The exact BEAM-facing function inventory lives in `ETS_BIF_REGISTRY` and
`ETS_HO_BIF_REGISTRY`. The generated compatibility matrix and differential
tests, rather than a hand-maintained list in this document, are the authority
for which OTP functions are present.

Both dispatch tables index their static function names by arity. Runtime
resolution probes those static names through a borrowed `&str`; it does not
allocate an owned function name for each interpreter dispatch.

Registry and match-spec atom inspection also borrows names from the term.
Dispatch introspection passes those borrowed names directly into registry
lookups. Owned strings are created only when the named-table index must retain
a name independently of the source term.

Hash-backed table clearing drains each bucket once, accounting for removed bag
objects during destruction instead of scanning every bucket before clearing
the same storage.

Element lookup acquires one keyed storage read lock and copies only the selected
element graph into the caller arena. The shared `/3` and `/4` path preserves the
distinction between an absent key and an invalid tuple position without a
preliminary membership lookup.

## Runtime ownership

The ordinary crate build selects the term-kernel composition and uses
`ResidentEtsRegistry`
with typed table roots. The old `EtsRegistry`, table store, match-spec
compiler, and BIF table modules are excluded from that build. Table identity
and option enums live in one representation-neutral module shared by both
compositions while the inverse callers are retired.

The selected registry also exposes an immutable `ac_tab` host query for the
scheduler's application-master and environment point reads. It accepts
canonical atom identities, checks the table's reader access, and advances
through one row or key event per step. A matching value leaves the table as
an independently owned term. The scheduler must drive the cursor to a
terminal result before interpreting a missing key.

The application-master wildcard scan retains the same immutable publication
and read-access decision. It matches `{{application_master, _}, Pid}` through
owned role projections, then yields one typed PID at a time. It visits every
row without imposing a table-size cap or building a process result list.

For isolated boot, the selected registry receives two independently owned
`{{env, kernel, Key}, true}` rows. It routes the fixed atom-tuple keys with
the term owner's exact lexical hash, inserts into an unpublished `set` draft,
and exposes the named table only after both rows are ready. An already live
`ac_tab` remains owned by OTP's application controller. The purpose-specific
hash helper shares tuple and atom framing with resident ETS lookups; it is
not an alternate hash policy for general keys.

Each VM owns one `EtsRegistry`. The scheduler environment shares that registry
behind an `RwLock`:

- directory changes such as table creation, destruction, and rename take the
  registry write lock;
- data operations take the registry read lock long enough to resolve the table;
  and
- an `Arc<Table>` keeps the resolved table alive while the operation uses the
  table's interior locks.

Construction requires the same `VmIdentityDomain` used by the VM's process
table. There is no zero-argument registry constructor: an independently minted
domain would make local process ownership ambiguous at assembly time.

There is no outer `Arc<RwLock<Table>>`. A `Table` keeps access, ownership,
identity, heir state, and storage independently synchronized. This matters for
read scaling: keyed operations on a sharded table do not contend on a single
table-wide reader count.

`EtsRegistry` is VM-owned state. A `TableId` is its internal numeric handle;
BEAM code sees an Erlang reference for an anonymous table or the atom for a
named table. Integer table IDs remain accepted by internal Rust callers but
are not returned through `ets:new/2`.

## Table storage

Hash-backed tables use an `IndexMap`; `ordered_set` uses a private AVL tree
shaped like OTP's tree backend. Values use a uniform object-vector
representation so the table type can apply its own uniqueness rule:

- `set` and `ordered_set` keep one object per key;
- `bag` keeps distinct objects for a key; and
- `duplicate_bag` also keeps duplicate objects.

The hash backend is indexed, not a plain hash map, because `ets:next/2` asks
for the entry that follows a key in the table's own iteration order. OTP
answers that in constant amortized time by hashing the key, walking its bucket
chain and advancing to the next occupied slot. A structure with no notion of
"the entry after this one" has to scan for the anchor instead, which makes a
full `first` plus `next` walk quadratic in the table. Finding the anchor by
hash and stepping to the next position reproduces OTP's shape, so a full walk
is linear.

That anchor lookup is also observable error semantics. On `set`, `bag`, and
`duplicate_bag`, `next/2`, `prev/2`, `next_lookup/2`, and `prev_lookup/2`
raise `badarg` when the supplied anchor is absent. A present anchor with no
neighbor returns `'$end_of_table'`. `ordered_set` does not require the anchor
to exist: it searches by comparison and returns the next or previous ordered
key. The hash backend decides presence and successor under one storage read
lock, including retained safe-fixtable tombstones, so concurrent mutation
cannot collapse an absent-anchor error into a terminal result.

Hash-table iteration order is insertion order. OTP does not promise any
iteration order for hash-backed tables, so portable code and differential
tests must not depend on the sequence; what DREAM does guarantee, as C BEAM
does, is that it is deterministic for a given operation sequence rather than
varying per VM start. Erasing a key normally swaps the last entry into the
freed slot, so it moves one unrelated key backwards in the order. That is
inside the ETS contract: a traversal that is not safe, on a table where keys
are deleted during it, may miss any key, find any key more than once, or fail.
The three safe traversals are unaffected — see the traversal section below.
Shard routing for the read-concurrency backend still uses a fixed-seed FxHash
builder, which is what keeps a sharded table's traversal order deterministic
across VM starts.

`ordered_set` uses ETS comparison for key identity. Numerically equivalent
keys such as `1` and `1.0` occupy the same slot even though the BEAM total term
order can distinguish their representations. Tree searches compare the
caller's borrowed key directly with the retained table key through that same
relation. Lookup, membership, next/previous traversal, range bounds, and
mutation searches therefore do not allocate or copy a temporary off-heap key.
Only a key that becomes table-owned is detached at insertion.

Ordered range traversal locates its lower bound once and then advances through
the physical AVL topology with a height-bounded stack. A single-tree
`ordered_set` streams matching objects directly into the caller's result, so a
range of `K` keys takes `O(log N + K)` tree steps without an intermediate
`K`-entry reference vector. The sharded read-concurrency backend retains a
final collected sort because lifecycle-mutable identities can make a shard's
physical topology differ from the current global term order.

The OTP 25 combined iteration family (`first_lookup`, `last_lookup`,
`next_lookup`, and `prev_lookup`) selects the key and copies its object vector
while holding the same storage read guard. It does not reacquire the backend
lock or search the selected key a second time.

VM-local pids, ports, and references follow the VM's visible node identity
through distribution activation, stop, and restart. As in OTP, an
`ordered_set` retains its existing physical tree topology when that visible
identity changes; keyed operations search the retained topology with the
current term comparison. This can make a retained row temporarily unreachable
by key even though traversal still reports it. DREAM preserves that pinned OTP
behavior rather than silently rebuilding the table.

## Term ownership

ETS storage is independent of every process heap. Objects are copied into an
off-heap arena on insert and copied into the caller's current arena on every
object-returning read. The rule applies to lookup, traversal, matching, slots,
folds, and updates, not just `ets:lookup/2`. Borrowing an input key while a
table lock is held does not retain that process-owned term; an object returned
from the table is still copied out in full.

`match_spec_compile/1` returns a magic reference whose payload owns the
validated off-heap source graph. The graph is reclaimed with the final
payload-bearing reference. A weak same-VM index permits ETF-round-tripped
references to reattach only while that payload remains live, and removes its
entry immediately when the payload is dropped.

Matching runs against the table's own storage, not against a copy of it. A
match-spec query with no key to narrow on walks the stored objects under the
backend read locks and copies out only what the spec produced, so a selective
`select` pays for its matches rather than for the table, and `select_count`
copies nothing at all. The result of a match-spec body can share the table's
off-heap cells (`['$_']` returns the stored object), so it is copied into the
reader's arena before it escapes the lock; that is the same copy-out the rule
above describes, just applied to the result instead of the candidate.

The `Stored` wrapper makes the copy-in boundary explicit. It can only be built
or mutated through helpers that detach terms into table-owned storage. Read
paths return ordinary `Term` values after copying out, so process collection
cannot invalidate table contents and table mutation cannot become visible
through a previously returned term.

The selected resident owner applies the same boundary without exposing a
process word or table-owned root between crates. `lookup/2`,
`lookup_element/3,4`, `member/2`, `delete/2`, and `take/2` retain a
version-qualified route while exact comparison is reduction-bounded. Element
lookup selects one tuple field from each table-owned object. Sets return the
selected field; bags preserve object order in a result list. The four-argument
form retains its process-owned default across collection and publishes that
exact root when the key is absent, without replaying the lookup. An invalid
element position still raises `badarg` after table access validation and
before key lookup, as OTP does.

For `set` and `ordered_set`, `insert/2` and `insert_new/2` first project the
configured tuple key into an inventoried process root, then detach the key and
complete object into independent table ownership. Hash collision order uses
exact term order; ordered-set routing uses OTP arithmetic order, so numeric
aliases such as `1` and `1.0` select one key class.

Mutation preparation is reversible and unpublished. Allocation refusal keeps
the opaque route and detached owners for retry. The table publication lock
checks the exact generation and swaps the prepared version in one
allocation-free commit. A stale generation discards the unpublished draft and
restarts discovery from the still-rooted source; it never replays a committed
edit. `insert_new/2` returns `false` directly from an exact selected route and
does not detach or publish anything. `delete/2` prepares an exact bucket or
ordered-tree removal and publishes it only after the `true` result is ready;
an absent key is an allocation-free successful no-op. `take/2` first retains
the complete selected object vector and imports its result list into an
inventoried process root. It then publishes the prepared removal after checking
the table generation, and only afterward exposes the retained result. A stale
generation discards the unpublished process result and rederives the key route;
an allocation refusal preserves the current cursor or restores the exact object
owners and build plan, according to the active stage.

## Concurrency and traversal

`{read_concurrency, true}` selects a 16-shard backend for both hash and ordered
tables. Keyed operations route to one shard. Full-table operations visit all
shards; ordered operations merge their views in BEAM key order.
Ordered routing canonicalizes numeric aliases by mathematical value rather than
by DREAM's immediate or boxed integer representation. Equal integer and float
keys therefore share a shard at the tagged-integer and signed-64-bit boundaries
as well as for ordinary small values.

Ordered traversal mirrors `erl_db_tree.c`'s static-stack acquisition. The first
reader to acquire a tree's reusable cursor can advance and republish it.
Concurrent `first`, `last`, `next`, and `prev` readers never wait for that
cursor: they search with an uncached traversal and leave the occupied cursor
unchanged. This preserves OTP's lifecycle-sensitive retained-tree behavior
without serializing read-concurrent traversal on a cursor mutex.

`write_concurrency` and `decentralized_counters` are parsed, retained, restored
from snapshots, and reported by `ets:info`, but they do not currently select a
different storage or counter implementation. The durable backlog records the
benchmark trigger for adding those implementations.

The `stats` info item retains OTP's internal eight-field hash tuple and `false`
for ordered tables. Its integer/float positions and growth/deletion invariants
match the pinned runtime. Exact numeric chain statistics are necessarily
backend-specific: OTP measures chained linear-hash buckets, while DREAM reports
its actual `IndexMap` capacity, object occupancy and deviation, fixation
tombstones, and storage-lock count. This is a deliberate, documented residual
for an item OTP itself labels internal and test-suite-only; DREAM does not
fabricate C-BEAM counters for structures it does not own.

The `binary` item walks table-owned stored terms rather than copied lookup
results. OTP dispatches this item before the ordinary DB_INFO lookup, so a
missing name or stale tid raises `badarg` for `binary` even though other info
items return `undefined`. A live call freezes one table publication and walks
its object graphs in bounded scheduler slices. It returns one
`{BinaryId, BinarySize, BinaryRefcCount}` descriptor per large refcounted binary
occurrence, including repeated aliases of one allocation. Large sub-binaries
retain and report their shared root identity and allocation size; values copied
through OTP's 64-byte on-heap threshold do not appear. The descriptor buffer
and process-heap list tail remain private to the inventoried request across
allocation retry and collection. The opaque identity is process-local and the
reference count describes DREAM's strong root owners, just as the OTP item is
implementation-specific and may change without notice.

The three exported internal BIFs used by `ets.erl` retain their protocol rather
than acting as aliases. `internal_request_all/0` returns a fresh reference and
queues exactly one `{Ref, Tables}` reply for every scheduler reported by
`system_info(schedulers)`; concatenating the replies yields the same node-local
directory snapshot as `ets:all/0`. DREAM's directory is VM-central, not split
by table-creation scheduler, so the genuine snapshot is carried in one reply
and the remaining scheduler replies are empty. This preserves the documented
cardinality and union without fabricating scheduler ownership for tables.

`internal_delete_all(Table, undefined)` takes every storage-shard write lock
before mutation, removes the complete table atomically, and returns the exact
object count, including duplicate instances. A non-`undefined` second argument
is OTP's trapped continuation-return path: after access and table validation it
is returned unchanged and storage is untouched. `internal_select_delete/2` is
the generic match-spec deletion path used by the public wrapper except for its
delete-all specialization; full scans likewise hold every shard write lock
before mutation. Both internal deletion BIFs charge scan reductions from the
pre-mutation object count.

`ets:info(T, write_concurrency)` reproduces OTP's status-flag derived value
rather than echoing the stored option: it is a pure function of the table's
type, access mode, and requested form. A `private` table always reports
`false`; `ordered_set` rejects the hash-only
`{debug_hash_fixed_number_of_locks, N}` tuple at creation (`badarg`); and the
`N` in that tuple is reduced to the hash backend's actual lock count
(`max(64, round_down_pow2(N))`) before read-back. tab2file writes that derived
value and file2tab re-applies it verbatim, matching OTP's `ets.erl::create_tab`.

Multi-key `insert` and `insert_new` operations hold one backend write
transaction across the whole batch. `insert_new` performs its membership check
under the same locks before writing. A sharded table acquires every shard
touched by the batch in index order; ordinary keyed operations still touch
only their routed shard.

The default-object forms `update_counter/4` and `update_element/4` validate the
complete operation against the keyed default before changing storage. An
invalid operation therefore leaves no row behind. A successful missing-key
update prepares the final row first and publishes it under the same keyed write
lock that checks for a concurrently-created row, so callers never observe the
unmodified default and concurrent updates do not overwrite one another.

`ets:take/2` removes and returns every object for a key as one atomic table
operation. Two processes that concurrently take the same key cannot both
receive its objects: one receives the complete stored row and the other
receives `[]`. The table releases its storage lock before copying those
removed objects into the caller's arena, preserving the ordinary ETS ownership
boundary without holding a table lock during deep copies.

Selection continuations and higher-order folds operate over an up-front
snapshot. This gives the Rust interpreter a resumable value without holding a
table lock while BEAM code runs. OTP permits concurrent traversal to observe a
moving table unless it is fixed; DREAM's snapshot is therefore a valid,
stronger view for the duration of that traversal.

ETS defines a traversal as safe only if the table is an `ordered_set`, the
whole traversal happens inside one ETS call, or `safe_fixtable/2` is held for
its duration. Anything else may miss a key, see a key twice, or fail outright
when keys are deleted while it runs. DREAM honors all three. `ordered_set`
answers `next/2` by term comparison, so it neither needs nor consults the key's
continued presence. The whole-traversal-in-one-call family — `select`, `match`,
the folds — snapshots. And fixation is real for the stepwise `first` / `next`
family on hash-backed tables, which is the one case that cannot snapshot
because it hands BEAM one key at a time.

While a hash-backed table is fixed, erasing a key empties its object vector but
leaves its slot in place. No live key changes position, so a concurrent walk
sees each of them exactly once, and the erased key remains usable as a `next/2`
anchor, so a loop that deletes the key it is standing on can still ask for that
key's successor. Lookup, membership, matching, folds, and `ets:info(T, size)`
treat the retained key as absent. `slot/2` exposes its retained position as an
empty list because the position itself is the traversal cursor; this keeps a
fixed, monotonically-increasing slot walk complete while it deletes returned
objects. The last fix released drops the retained slots. This is OTP's own
mechanism — `erl_db_hash.c` marks an erased term pseudo-deleted and leaves it
linked in its bucket chain while the table is fixed, matches it from the
`next/2` anchor search but from no other keyed search, and unlinks it on the
last unfix.

The numeric hash-slot geometry remains backend-specific. OTP exposes the
current linear-hash bucket range, including empty buckets; DREAM exposes its
own indexed hash positions, including fixation tombstones. Both satisfy the
documented debugging traversal: start at zero, advance through every slot,
stop at `'$end_of_table'`, and use `safe_fixtable/2` when deleting concurrently.
Portable code cannot assume the same sentinel index or bucket assignment on
two different ETS backends. `ordered_set` is not backend-arbitrary here:
`slot/2` returns the exact I-th object in BEAM key order on both runtimes.

`safe_fixtable/2` also tracks the observable logical fixation state, including
per-process counts and timestamps. A sparse per-process reverse index records
only tables with live fixes: process exit releases that process's outstanding
fixes, including their retained slots, without scanning or locking every table
in the VM. The per-table state remains authoritative for counts and timestamps,
and table deletion removes its reverse-index entries.

## Lifecycle and access

Every table has one owner. When the owner exits, the default scheduler calls
`EtsOwnerExitHook`; the selected scheduler settles the same rule directly in
the VM-qualified resident directory:

- a table with a live configured heir transfers to the heir and emits the
  `ETS-TRANSFER` message when configured with `{heir, Pid, Data}`;
- the `{heir, Pid}` shorthand transfers ownership silently, matching OTP's
  internal no-value sentinel rather than inventing default transfer data; or
- the table is removed.

Selected settlement removes an unheired table from its name, reference, and
table indexes under one directory generation. A live-heir transfer changes
the table owner before the scheduler queues the message. Named handles remain
canonical atoms, anonymous handles are rebuilt as their payload-bearing magic
references, and transfer data crosses as an immutable owned role. Destination
capacity retry therefore retains the exact semantic source without exposing a
process word or a raw detached term.

`give_away` performs the same ownership transfer explicitly. Access checks use
the calling process and the current access mode. Public Rust entry points retain
the caller's `dreamvm_term::Pid` provenance through the check; presenting an
equal-looking canonical PID or a PID imported from another VM cannot acquire
owner or access rights. This validation applies even to `public` tables:
`public` permits another process in the same VM to read and write; it does not
turn a foreign or external pid into a valid caller. A table resolved before a
concurrent deletion stays memory-safe through its `Arc`, while the directory no
longer exposes it to new operations.

The registry defaults to OTP's `DB_DEF_MAX_TABS` limit of 8,192 tables. A
smaller configured `+e` value is clamped to that default, matching OTP; larger
limits are honored.

## Match specifications

One compiler and evaluator supports the ETS table dialect and OTP's
target-specific trace dialects:

- `compile_match_spec` and `MatchSpec::run` implement the ETS table dialect;
- `compile_trace_match_spec` and `MatchSpec::run_trace` add trace-only forms and
  return both a value and requested `TraceActions`. The public compiler selects
  the Call target used by call-trace runtime evaluation and
  `match_spec_test/3`.

Pre-publication validation carries an explicit target. Receive patterns get
OTP's base trace forms, Send patterns additionally permit process-trace forms
such as `{process_dump}`, and Call plus on-load patterns also permit call-only
forms such as `{caller}`. These correspond to the `DCOMP_TRACE`,
`DCOMP_ALLOW_TRACE_OPS`, and `DCOMP_CALL_TRACE` flags selected by OTP's
`erts_match_set_compile_trace`.

The interpreter applies trace actions because process flags and the live call
stack belong above this crate. It also supplies the caller MFA and process dump
through `MatchEnv` for the trace-only `{caller}` and `{process_dump}` forms.
This keeps the shared expression semantics in one place without introducing an
upward dependency from ETS to the interpreter.

`MatchEnv::for_caller` supplies the process context needed by `self/0` and
`node/0`. In `MatchEnv::detached`, those context-dependent operations fail the
guard rather than inventing an identity. Normal BEAM-facing select paths always
have a caller; detached evaluation is for internal callers and direct Rust use.

Guard and body failures follow match-spec rules: a failing guard rejects the
clause, while a body expression evaluated under match-catch produces the atom
`'EXIT'`. Trace-only forms are rejected by the table dialect.

With `term-heap-kernel-migration`, trace match programs use the selected
owned-source compiler and evaluator. Compilation moves the exact `OwnedTerm`
source into a resumable cursor. Pending work and capacity requests retain that
same source, and a rejection returns it unchanged. Successful publication
moves the source into an immutable `SelectedTraceMatchProgram`; its structural
index and bytecode contain only scalar metadata and program-qualified node
identities. They contain no executable term word, heap coordinate, or storage
owner.

Selected evaluation is also resumable. It returns typed pending, capacity,
semantic-request, ready, and failure outcomes. Input paths and value recipes
are qualified by the evaluation identity, while program literal nodes are
qualified by the program identity. Semantic replies carry a move-only request
generation and are accepted once, so a stale reply, a duplicate reply, or a
reply from another evaluation fails closed. The destination re-resolves each
input path under its current resident lease and publishes the completed body
result through destination-owned storage. The ETS layer never reconstructs a
resident term or retains that lease.

The selected opcode vocabulary covers the complete pinned trace dialect,
including sequential-trace token forms, trace-control-word forms, display,
caller-line and current-stacktrace inspection, target-specific process trace
operations, and the ordinary match-spec guard BIFs. Compile-time target and
guard restrictions follow OTP's trace compiler flags; runtime term semantics
remain destination-owned.

Every source event, scalar chunk, container edge, validation task, input-path
probe, recipe build, and trace action consumes bounded work. Capacity growth is
source-free. The compiler enforces a syntax-node and variable-slot admission
bound before publication, and the evaluator interns linked input paths so a
reused path does not create another coordinate. A program-literal cursor
restarts from the immutable source when exact literal bytes are needed, charges
every skipped event, and exposes only the selected node's closed event subtree.
The default feature composition continues to use the existing `MatchSpec`
compiler and evaluator. The selected local-call consumer currently admits the
fixed rootless subset consisting of one wildcard clause with no guards and an
empty body. Admission follows only a fixed number of syntax-index edges after
the bounded compile, so unsupported selected programs are rejected before
registry mutation without an uncharged source rescan. The rest of the compiled
vocabulary remains available for the producer-to-consumer cuts that can supply
its resident semantic requests.

Compilation records the widest clause's binding slots once. Evaluation reuses
a scheduler-thread binding buffer across objects and resets its values between
clauses, mirroring OTP's compiled `num_bindings` and reusable match
pseudo-process. Table scans therefore do not traverse the pattern again or
allocate a fresh binding vector for every candidate.

Recursive match-spec compilation is capped at 256 active compiler frames.
Deeper heads, guards, or bodies return the named compile error `Excessive
nesting; system limit reached` and ETS BIFs raise `error:system_limit` rather
than exhausting the scheduler thread's native stack. A failed compile releases
its depth state before the next spec is compiled. This mirrors the
native-stack guard in OTP 29.0.5's `dmc_expr` while using a conservative bound
measured against DREAM's 16 MiB debug and release scheduler stacks. OTP may
compile deeper source when its native stack still has room, so the exact depth
at which the resource limit is observed is implementation-dependent.

BEAM-facing table operations preserve OTP's validation precedence around that
typed compiler failure. They resolve the table and check access first, then
validate a chunk limit where present, and only then compile the source. A
missing or inaccessible table and a nonpositive chunk therefore remain
`badarg` even when the source would cross DREAM's compiler bound. Match and
match-object use the same ordered select path after lifting their pattern.
`select_replace/2` additionally checks every clause's key preservation before
compilation, as OTP's backend `analyze_pattern` does. Its structural comparison
uses an explicit worklist, so this earlier check is not a second recursive
native-stack hazard. Within a constructed key, `{const, T}` resumes literal
comparison for scalar, list, tuple, and bitstring shapes just as OTP does; it is
not restricted to tuple payloads. Map patterns remain non-preserving because
they can match unknown extra pairs. A key-changing clause remains `badarg` even
when a later clause would reach the compilation limit.

The same target-aware trace compiler validates every `trace_pattern` entry
point, including MFA, event, and on-load patterns, before the trace registry
changes. Invalid syntax remains `badarg`; crossing DREAM's compiler depth bound
is `system_limit` and preserves the previously installed pattern. Runtime call
trace evaluation recompiles with the same Call dialect and never treats a
compiler failure as an unconditional match. Event match-spec source is
currently retained for read-back but is not yet evaluated during send or
receive emission.

## Snapshot files

`ets:tab2file/2,3` and `ets:file2tab/1` use the `erly-ets-snapshot` and
`erly-disk-log` format crates. The on-disk representation follows OTP's
`disk_log` halt-log framing and preserves the table options represented in the
snapshot header. Format parsing errors remain typed at the boundary and are
translated to the BEAM result shape by the BIF shim.

`file2tab/1` returns the restored table's public BEAM handle and uses that same
handle while loading objects: the name atom for a named table, or the ETS
magic-reference tid for an unnamed table. Internal numeric `TableId` values do
not escape through snapshot restore. `tab2file/3` validates the table before
its options or destination, returns `unknown_option` and `malformed_option`
failures as ordinary `{error, Reason}` values, and leaves the destination
untouched when validation fails. A missing atom name or stale ETS tid is a
well-formed table identifier and returns `{error,badtab}`; tuples, integers,
and ordinary references are invalid identifiers and raise `badarg`.

## Errors

`EtsError` is the Rust boundary type. BEAM-facing dispatch converts it to the
OTP exception shape, including EEP-54 `error_info` causes where OTP exposes a
specific reason such as access, position, table type, or system limit.

The public `ets:info/1,2` boundary returns `undefined` only for a missing named
atom or stale ETS magic-reference tid. Integers, tuples, binaries, lists, and
ordinary references are invalid table identifiers and raise `badarg` even
though the registry retains numeric IDs for internal Rust callers.
`repair_continuation/2` preserves the OTP Erlang wrapper boundary: a term that
does not match a continuation clause raises `function_clause` with
`ets:repair_continuation/2` as the top frame, while a shaped continuation with
an invalid match specification retains the `match_spec_compile/1` `badarg`.

Do not replace a specific ETS error with a generic `badarg` merely because the
exception class is the same. The cause map is observable to BEAM code and is
covered by differential tests.

## Layer boundaries

`dreamvm-ets` may depend on term, process, error, atom, ETF, and BIF-trait
layers below it. It also uses the standalone `erly-*` format and identity
crates. It must not depend on the interpreter or scheduler.

The interpreter consumes the ETS dispatch tables and supplies process context.
The scheduler owns the registry, invokes the owner-exit hook, and aggregates
VM-level introspection. Snapshot formatting stays in the format crates so this
crate does not duplicate wire-format logic.

## Verification

Use real BEAM calls and the pinned OTP runtime as the compatibility oracle.
The useful focused commands are:

```bash
cargo test -p dreamvm-ets --lib
cargo test -p dreamvm-ets --test oracle
cargo test -p dreamvm-ets --test concurrent_stress
cargo test -p dreamvm-ets --test insert_new_and_all
cargo test -p dreamvm-ets --test match_spec_allocations
cargo test -p dreamvm-ets --doc
cargo xtask check-compat-matrix
```

Criterion targets `ets_ops` and `ets_read_concurrency` cover the common data
paths and read-scaling behavior. Optimization work should include a workload
that demonstrates the contention being removed; benchmark results belong with
the change or in a benchmark artifact, not as a permanent status diary here.

Primary OTP sources:

- `erts/emulator/beam/erl_db.c`
- `erts/emulator/beam/erl_db_hash.c`
- `erts/emulator/beam/erl_db_tree.c`
- `erts/emulator/beam/erl_db_util.c`
- `lib/stdlib/src/ets.erl`

When the Rust implementation and this document disagree, fix the document or
the implementation. When DREAM and OTP disagree on BEAM-visible behavior,
verify the pinned OTP source and differential first; do not preserve the
divergence as a DREAM-specific interpretation.
