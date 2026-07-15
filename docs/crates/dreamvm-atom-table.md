# dreamvm-atom-table

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The in-VM atom table for DREAM. Owns the `AtomTable` struct (sharded
hash + segmented array layout), the `intern` / `by_index` / `by_name`
lookup paths, an index-recycling allocator with 16-bit generation
counter for ABA prevention, and an atom GC root walker that the GC
subsystem will call at v0.2+. Also owns the atom-creation rate limiter
(configurable cap; default matches OTP's `+t` 1M-atom limit) and the
`TenantId` newtype hook for per-tenant partitioning (tenant=0 sentinel;
per-tenant dispatch is OUT of scope for DREAM). Sits at layer 5,
above `dreamvm-term` (layer 4), which owns the `AtomIndex` packed
in-VM shape; the split resolves the circular dep that would arise if
`Repr::Atom(AtomIndex)` in `dreamvm-term` depended on the table.

## Scope

- **`pub struct AtomTable`** -- the top-level table. All internals are
  private; the public surface is the methods below. Internally:
  - `shards: Box<[Shard]>` -- a fixed `SHARD_COUNT = 16` shards. Shard
    selection is `hash(name) & 0xF`. Each shard holds its state behind
    a single `RwLock<ShardState>`; the read path takes the shard read
    lock, the write path takes the shard write lock (a true lock-free
    read path is deferred to v0.2 per the progression below).
  - `cap: u32` -- maximum distinct atoms across all shards.
  - `total_count: AtomicU32` -- live atom count across all shards
    plus any capacity slots claimed by in-flight insertions.
- **`ShardState`** (private) -- per-shard mutable state behind the
  `RwLock`:
  - `by_name: HashMap<Arc<str>, u32>` -- name to *shard-local* index
    (not the global packed index). The key is the same `Arc<str>` as
    the entry's `name`, so interning a new atom allocates the string
    once.
  - `entries: Vec<AtomEntry>` -- shard-local-index to entry. Grows as
    atoms are allocated.
  - `freelist: Vec<u32>` -- recycled shard-local indices available to
    the allocator.
- **`AtomEntry`** (private) -- per-atom data. Not part of the public
  surface; exposed only through the lookup methods:
  - `name: Arc<str>` -- canonical UTF-8 name stored as an `Arc<str>`
    so `by_index` returns a cheap clone (one atomic refcount bump,
    no heap allocation) rather than allocating a new `String` per
    lookup.
  - `ord0: u32` -- first up-to-4 bytes packed with OTP's staggered-
    shift formula for fast lexicographic comparison (preserves BEAM's
    ord0-then-memcmp ordering).
  - `generation: u16` -- bumped on free; ABA detection.
  - `gc_mark: AtomicU8` -- set by the root walker; cleared at GC
    cycle start. Placeholder at v0.1 (always 0); wired at v0.2+.
- **`pub fn new(cap: u32) -> Self`** / **`impl Default`** -- construct
  a table with the given cap (max atom count). `Default` uses the
  OTP-default cap (1,048,576). `cap` must be positive and at most
  `16_777_215` (the 24-bit index ceiling); debug builds assert,
  release builds clamp defensively. There is no `TenantId` constructor
  argument: the tenant hook is a per-call parameter on
  `intern_in_tenant`, not a table-construction argument.
- **`pub fn intern(name: &str) -> Result<AtomIndex, AtomTableError>`**
  -- the public intern path; equivalent to `intern_in_tenant(name,
  TenantId(0))`. Hash name; check the shard's `by_name`; if found,
  return the existing `AtomIndex`. If not found: enforce the VM cap with
  an atomic compare-exchange, reserve the process-wide immediate-term
  identity, pop a recycled shard-local index from the freelist (or allocate a
  fresh one), insert into `by_name` and `entries`, and return the new
  `AtomIndex`. No VM-local entry is published if the process-wide reservation
  fails. `CapExceeded` reports the VM quota, `ProcessCapacityExceeded` reports
  aggregate exhaustion across co-resident VMs, and `NameTooLong` reports the
  255-character BEAM limit.
- **`pub fn intern_in_tenant(name: &str, tenant: TenantId) -> Result<
  AtomIndex, AtomTableError>`** -- the per-tenant intern path that
  `intern` delegates to. `tenant` must be `TenantId(0)` (per-tenant
  dispatch is OUT of scope for DREAM; the parameter reserves the API
  surface). The tenant value is not stored on the entry.
- **`pub fn by_index(idx: AtomIndex) -> Option<Arc<str>>`** -- index-
  to-name lookup. Returns a cloned `Arc<str>` (one atomic refcount
  bump; no heap allocation). Validates generation match before
  returning; returns `None` on generation mismatch (stale reference
  after GC recycle).
- **`pub fn by_raw_index(raw: u32) -> Option<Arc<str>>`** -- name
  lookup for a raw global index *without* a generation check, used by
  `erlang:list_to_ref/1` / `list_to_port/1` when parsing the numeric
  channel-number slot in `"#Ref<N.X.Y.Z>"` format (the caller obtained
  `N` from a string, not a live in-VM reference, so no ABA guard
  applies). Returns `None` for an out-of-range or empty slot. (See the
  cross-crate note in *Open questions* on channel-number density vs
  OTP's dense `atom_val`.)
- **`pub fn ord0(idx: AtomIndex) -> Option<u32>`** -- returns the
  `ord0` field for a live `AtomIndex`. Returns `None` on generation
  mismatch or out-of-range index (same gate as `by_index`).
- **`pub fn by_name(name: &str) -> Option<AtomIndex>`** -- name-to-
  index lookup. Returns `None` if atom is not interned.
- **`pub fn len(&self) -> u32`** / **`pub fn is_empty(&self) -> bool`**
  -- current atomic count across all shards. It can briefly include a slot
  claimed by an insertion that has not published its entry yet.
- **Index-recycling allocator with 16-bit generation counter** -- on
  GC recycle the freed `AtomEntry`'s `generation` is incremented;
  the new `AtomIndex` carries the incremented generation. A stale
  `AtomIndex` holding the old generation will fail the generation
  check in `by_index`; this is ABA prevention. 16-bit width gives
  65536 recycle cycles before wraparound -- sufficient for years of
  continuous operation; the invariant is a real safety guarantee, not
  a heuristic.
- **Atom GC root walker** -- `pub fn walk_roots<F: FnMut(AtomIndex)>(
  &self, f: F)`. Intended for the GC subsystem to mark live atoms
  before sweep. At v0.1 the API is defined and compiles but is a
  no-op: it does not traverse the entries and ignores the callback,
  because v0.1 has no GC pressure (no `dreamvm-gc` crate yet). The
  live-atom traversal -- walk `entries`, invoke `f` for live entries --
  is wired at v0.2+ when the GC caller exists.
- **Atom-creation rate limiter** -- `cap: u32` enforced at intern
  time. Default cap: 1 048 576 (matching OTP's `+t` atom table limit).
  Configurable up to 16 777 215 (the 24-bit index ceiling; callers
  MUST pass cap <= 2^24-1; release builds silently clamp as a
  defensive measure, debug builds assert). When cap is exceeded:
  returns `AtomTableError::CapExceeded` (structured error); does not
  panic. This is a *deliberate additive divergence* from OTP: OTP's
  `index_put_entry` calls `erts_exit(ERTS_DUMP_EXIT, ...)` and aborts
  the whole emulator when the atom table is full
  (`erts/emulator/beam/index.c:75-90`). DREAM instead follows the
  resilience doctrine of hard caps as correctness bounds
  (`docs/stewardship/resilience.md`): the crate returns a typed error,
  and the BIF caller (`dreamvm-bif-erlang`) is responsible for
  terminating the *offending process* with a `system_limit` exit
  rather than destabilizing the VM. The crate itself never decides to
  continue or abort -- it reports the bound and lets the caller route
  the BEAM-level outcome. When an atom name exceeds 255 *characters*
  (the OTP `MAX_ATOM_CHARACTERS` per-atom invariant, measured in
  Unicode codepoints, not bytes): returns `AtomTableError::NameTooLong`
  rather than `CapExceeded` to distinguish per-atom rejection from
  table-level resource exhaustion.
- **Process-wide immediate-term reservation** -- every newly admitted VM atom
  is also reserved through `dreamvm-term`'s fallible registry path before the
  VM entry becomes visible. This is necessary because atom `Term` words carry
  a compact process-wide index even though admission policy belongs to one VM.
  A process hosting many VMs can therefore receive
  `AtomTableError::ProcessCapacityExceeded` after their disjoint atom sets fill
  that representation. The error is typed and the VM table remains unchanged.
- **Latin-1 and UTF-8 hashing path** -- `intern` accepts `&str`
  (UTF-8). A separate `intern_latin1(bytes: &[u8])` path handles
  OTP-compat Latin-1 atoms (encoded as 0xC2/0xC3-led 2-byte UTF-8
  sequences for codepoints 0x80-0xFF; collapses to canonical form
  before hashing, matching BEAM's hashpjw Latin-1 clutch behavior).
  Cross-node atom encoding via ETF is correct because both nodes
  intern the same canonical name.
- **`pub struct TenantId(u32)` newtype** -- per-tenant partitioning
  hook. The only valid value is `TenantId(0)` (the sentinel), passed
  as the `tenant` argument to `intern_in_tenant`; `intern` supplies it
  implicitly. It is *not* a constructor argument -- `AtomTable::new`
  takes only `cap`. Per-tenant atom partitioning is OUT of scope for
  DREAM; the sentinel exists for future flexibility but no per-tenant
  dispatch is planned, so a non-zero tenant is an internal-contract
  violation that cannot arise from `.beam` input in single-tenant
  DREAM (debug builds assert; release builds proceed against the
  single global table).

## Out of scope

### Out of domain

- **Canonical `AtomId` identity type.** Lives in `erly-symbols`.
  `dreamvm-atom-table` re-exports `erly_symbols::AtomId` but does not
  own it; the canonical cross-crate identity is not forked here (per
  ADR 0004).
- **Packed in-VM `AtomIndex` shape.** Lives in `dreamvm-term`. The
  24-bit index + 16-bit generation encoding inside a `Term` tag word
  is `dreamvm-term`'s responsibility; this crate allocates index
  values but does not define the bit layout they live in.
- **Source-AST atom representation.** Lives in `erly-erl-term`. Atom
  literals in parsed Erlang source are an erly concern; this crate
  owns only the runtime table, not the AST.
- **ETF atom encoding / decoding.** Lives in `erly-etf`. ETF sends
  atom names over the wire; the receiver re-interns locally via this
  crate's `intern`. The encoder/decoder is not here.
- **Atom comparison ordering (`compare_atoms`).** Lives in
  `dreamvm-term`. Ordering uses `ord0` from `AtomEntry` (exposed via
  a read accessor here) but the comparison logic is a `dreamvm-term`
  concern to keep term ordering co-located with `Term`'s `Ord` impl.

### Deferred (with engineering reason)

- **Per-tenant atom partitioning.** The `TenantId(0)` sentinel
  reserves the API surface; per-tenant dispatch is OUT of scope for
  DREAM. No per-tenant cap enforcement or cross-tenant atom scoping is
  planned.
- **Lock-free read path for `by_name`.** v0.1 uses per-shard rwlocks
  for both reads and writes. A true lock-free read path (RCU or
  epoch-based reclamation) lands at v0.2 alongside the sharded
  locking improvements. *Engineering reason:* lock-free reclamation
  requires the v0.2 hazard-pointer or epoch infrastructure; v0.1
  does not need the throughput headroom (factorial is not read-
  bottlenecked on the atom table).
- **Concurrent / incremental GC marking.** The root walker API ships
  at v0.1; concurrent marking (spreading GC cost across mutator
  threads) is a v0.6 multi-scheduler concern. *Engineering reason:*
  concurrent marking requires the GC scheduler; the stop-the-world
  walk is sufficient and correct for the current substrate.
- **Bulk-create fast path for module load.** Loading a large module
  creates many atoms in a burst. An optimized batch-insert path
  (lock the shard once, insert all module atoms, release) lands at
  v0.3+. *Engineering reason:* module load bulk-atom creation is not
  exercised until the full loader + interpreter pipeline exists at
  v0.2+; optimizing it before it appears in a profile is premature.
## Definition of done (v0.1)

- `AtomTable`, `AtomEntry`, `TenantId`, `AtomTableError` types
  defined and public.
- `intern`, `by_index`, `by_name`, `ord0` implemented and exercised
  by tests.
- Index recycling with 16-bit generation counter implemented; `intern`
  pops from `free_indices` before allocating a fresh index.
- `walk_roots` API defined and compiles; not wired to a GC caller.
- Atom-creation cap enforced in `intern`; `CapExceeded` variant
  reachable and tested. `NameTooLong` variant surfaces for atoms
  exceeding the 255-character BEAM limit (codepoints, not bytes);
  reachable and tested.
- Latin-1 intern path (`intern_latin1`) implemented; canonical
  UTF-8 collapse tested against a curated OTP-derived expected (see
  Test strategy below).
- Real-fixture tests: intern atoms from `factorial.beam` fixture;
  verify each name round-trips via `by_index`; verify all indices are
  distinct; verify count matches atom table size in fixture.
  Separately: simulate GC by manually incrementing generation and
  pushing to `free_indices`, verify generation counter prevents ABA
  (stale `AtomIndex` returns `None` from `by_index`; fresh intern
  reuses slot with bumped generation).
- Scope doc bumped to `Status: ready` after the release-readiness
  walk per ADR 0005.

## Performance budget

"Don't be embarrassing" per `docs/stewardship/performance-bar.md`
v0.1 allowance. Criterion harness and measured budgets land at v0.2
alongside the lock-free read path.

Indicative targets (not yet measured, not gates for v0.1):
- **`intern` (existing atom, read path):** under 100 ns. Shard hash +
  shard read-lock acquire + hash-map lookup.
- **`intern` (new atom, write path):** under 1 us. Shard write-lock +
  hash-map insert + entry array write.
- **`by_index` lookup:** under 50 ns. Bounds check + entry array
  access + generation check + `Arc` clone (one atomic refcount bump).
- **`by_name` lookup:** under 100 ns. Same as `intern` read path
  without the insert branch.

Benchmarks deferred to v0.2. Multi-threaded contention benchmarks are
also v0.2 work once the lock-free read path lands.

## Test strategy

- **Constructed-input tests:** table invariants -- intern the same
  atom twice returns equal `AtomIndex`; `by_index(by_name("foo"))`
  round-trips; `by_index` of a stale generation returns `None`;
  `free_indices` depleted before sequential allocation; cap enforced;
  `NameTooLong` reachable via `intern_latin1`; `ord0` accessor
  returns correct packed bytes and `None` on stale index.
- **Real-fixture tests (`tests/factorial_atoms.rs`):** intern atoms by
  name extracted from the committed `factorial.beam` fixture; verify
  each interned name round-trips via `by_index`; verify all indices
  are distinct; verify intern count matches fixture atom table length.
- **Property tests:** `intern_then_lookup_returns_original_name` --
  any valid name interns and round-trips. `intern_twice_returns_same_index`
  -- interning the same name twice yields equal `AtomIndex`. Uses
  `proptest`.
- **Differential oracle:** implemented in `tests/oracle.rs` against
  `tests/oracles/atom_table_oracle.toml` (14 entries, OTP 29.0.1): `ord0`
  collation keys for insert-order, edge cases, Unicode atoms, and the
  255-character max-length atom, plus round-trip / duplicate-of /
  max-length-guard checks and a Latin-1 / UTF-8 canonical-form companion
  test. Per ADR 0008. The `ord0` values are hand-captured against the
  pinned OTP (each carries the `Ord0` snippet in the file header), the
  same convention as `gen-bif-oracle` -- a from-scratch regenerator
  would have to reconstruct the formula exactly, so the committed
  hand-captured values with their OTP citation are the proof. A
  toolchain-probe `gen-atom-table-oracle` xtask subcommand (mirroring
  `gen-bif-oracle`) is the missing authoritative-refresh entry point;
  it is a cross-crate `xtask` item (see *Open questions*).

## Runtime stance

Sans-io. Pure data and algorithms. No `tokio`, `async-std`, `socket2`,
or `mio` dependencies; no async functions. Per ADR 0002, foundation
tier (layers 4-5).

## Dependencies

- `dreamvm-term` (workspace dep). `AtomIndex` and the process-wide immediate
  atom registry.
- `erly-symbols` (workspace dep). Canonical `AtomId` re-exports.

## Open questions

- **Channel-number index space vs OTP's dense `atom_val` (cross-crate).**
  DREAM's public global index is `(shard_id << 20) | shard_local_index`,
  so e.g. shard 1 slot 0 is `0x100000` (1 048 576). OTP's external
  channel number for a remote node is the *dense* atom index
  `atom_val(sysname)` (a monotonic `0..MAX_ATOM_INDEX` counter, with 0
  reserved for the local node;
  `erl_node_container_utils.h:101-116`), and `erts_channel_no_to_dist_entry`
  only accepts dense live atom indices (`cno >= atom_table_size()` /
  `atom_tab(cno) == NULL` reject;
  `erl_node_tables.c:316-334`). `dreamvm-bif-erlang`'s ref/pid/port
  formatting (`process.rs::ref_node_slot`) uses `idx.index()` as the
  channel number and resolves the inverse via `by_raw_index`, so
  `ref_to_list/1` / `pid_to_list/1` / `port_to_list/1` can emit a
  channel number OTP would never print for the same remote node, and
  `list_to_ref/1` / `list_to_port/1` parse DREAM's number space back.
  This is a real BEAM-observable divergence in ref/pid/port textual
  round-tripping. The fix spans this crate's index layout (a dense
  monotonic global counter instead of shard-packing), `dreamvm-term`'s
  `AtomIndex::pack` / decode, and `dreamvm-bif-erlang`'s channel-number
  plumbing -- an architectural change beyond this crate's scope.
  Surfaced for the PM as a cross-crate item; not fixed here.
- **`gen-atom-table-oracle` xtask probe (cross-crate).** ADR 0008
  §48-53 names a dedicated `cargo xtask gen-<crate>-oracle` as the
  single authoritative refresh path for a committed oracle. The
  atom-table oracle has none; the precedent (`gen-bif-oracle`) is a
  toolchain probe, not a regenerator, that re-checks the pinned OTP is
  present and answering. Adding the equivalent `gen-atom-table-oracle`
  probe touches `crates/xtask/` -- a cross-crate item for the PM.
- **Shard count default.** 64 vs 256 shards -- needs a benchmark
  under concurrent write workloads to settle. Deferred to v0.2 when
  the lock-free read path lands and contention matters.
- **`AtomName` inline threshold.** Inline storage for short names
  (SSO-style) vs always-boxed. Threshold TBD; likely 15 or 23 bytes
  (fits a `[u8; 15]` + length byte in 16 bytes). Benchmark on module-
  load workload at v0.2 to confirm the threshold earns its complexity.
- **`walk_roots` signature finalization.** The v0.1 signature
  `fn walk_roots(&self, mark: impl FnMut(AtomIndex))` may need to
  carry a GC epoch parameter for the concurrent marking path at v0.3.
  Defer until `dreamvm-gc`'s root-walker contract is settled.
- **`badatom` error class for stale refs.** The design doc describes
  a `badatom` error class for stale atom references detected at
  comparison time. At v0.1 `by_index` returns `None` on mismatch;
  whether that surfaces as `badatom` at the interpreter level is a
  `dreamvm-error` question. Coordinate when `dreamvm-error`'s
  exception taxonomy is written.

### v0.3 post-mortem follow-ups (v0.4 pickup)

Items surfaced during the v0.3 buildout that don't block v0.3
release but need v0.4 attention.

- **AtomTable interior-mutability contention under multi-scheduler**
  (post-mortem E). `Arc<AtomTable>` shared across scheduler +
  process table; `intern(&self)` takes `&self`. If the impl is
  `Mutex<HashMap>`, every atom intern is a contention point. Spawn-
  intent records MFA atoms; spawn storms hammer it. Untested at
  multi-scheduler. v0.4 multi-pool landing will surface this. Fix
  options: sharded interior `Mutex<HashMap>`; `DashMap`; lock-free
  string-intern table.
- **Atom rate-limiter not present** (post-mortem K). A pathological
  `.beam` with 100k unique atoms exhausts the table. The cap at
  `intern` time is the primary defence; a per-caller creation budget
  is deferred hardening with no specific milestone trigger.
