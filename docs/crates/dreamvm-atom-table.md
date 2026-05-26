# dreamvm-atom-table

Status: not started
Milestone: v0.1
Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The in-VM atom table for DREAM. Owns the `AtomTable` struct (sharded
hash + segmented array layout), the `intern` / `by_index` / `by_name`
lookup paths, an index-recycling allocator with 16-bit generation
counter for ABA prevention, and an atom GC root walker that the GC
subsystem will call at v0.2+. Also owns the atom-creation rate limiter
(configurable cap; default matches OTP's `+t` 1M-atom limit) and the
`TenantId` newtype hook for per-tenant partitioning (tenant=0 sentinel
at v0.1; full multi-tenant machinery lands v0.5+). Sits at layer 5,
above `dreamvm-term` (layer 4), which owns the `AtomIndex` packed
in-VM shape; the split resolves the circular dep that would arise if
`Repr::Atom(AtomIndex)` in `dreamvm-term` depended on the table.

## Scope

- **`pub struct AtomTable`** -- the top-level table. Internally:
  - `by_name: ShardedHashMap<AtomName, AtomIndex>` -- name-to-index
    lookup. Per-shard rwlocks (64-256 shards; configurable). Write
    path acquires the relevant shard lock; read path acquires the same
    shard lock for reads (lock-free path deferred to v0.2 per the
    progression below).
  - `by_index: SegmentedArray<AtomEntry>` -- index-to-entry lookup.
    Mirrors BEAM's segmented pointer array (`seg_table`); segments
    are 1024 entries.
  - `free_indices: ConcurrentQueue<AtomIndex>` -- recycled indices
    available to the allocator.
  - `next_index: AtomicU32`, `total_atoms: AtomicU32`, `cap: u32`.
- **`pub struct AtomEntry`** -- per-atom data:
  - `name: AtomName` -- UTF-8 bytes; inline if short, boxed if long.
  - `ord0: u32` -- first 3-4 bytes packed for fast lexicographic
    comparison (preserves BEAM's ord0-then-memcmp ordering).
  - `generation: u16` -- incremented on recycle; ABA detection.
  - `gc_mark: AtomicU8` -- set by the root walker; cleared at GC
    cycle start.
  - `refcount: AtomicU32` -- reserved; used by multi-tenant path
    at v0.5+.
- **`pub fn intern(name: &str) -> Result<AtomIndex, AtomTableError>`**
  -- the public intern path. Hash name; check `by_name`; if found,
  return existing `AtomIndex`. If not found: pop from `free_indices`
  (recycled slot) or allocate next sequential index; insert into
  `by_name` + `by_index`; enforce cap; return new `AtomIndex`. Cap
  exceeded surfaces as `AtomTableError::CapExceeded`.
- **`pub fn by_index(idx: AtomIndex) -> Option<&str>`** -- index-to-
  name lookup. Validates generation match before returning; returns
  `None` on generation mismatch (stale reference after GC recycle).
- **`pub fn by_name(name: &str) -> Option<AtomIndex>`** -- name-to-
  index lookup. Returns `None` if atom is not interned.
- **Index-recycling allocator with 16-bit generation counter** -- on
  GC recycle the freed `AtomEntry`'s `generation` is incremented;
  the new `AtomIndex` carries the incremented generation. A stale
  `AtomIndex` holding the old generation will fail the generation
  check in `by_index`; this is ABA prevention. 16-bit width gives
  65536 recycle cycles before wraparound -- sufficient for years of
  continuous operation; the invariant is a real safety guarantee, not
  a heuristic.
- **Atom GC root walker** -- `pub fn walk_roots(&self, mark: impl
  FnMut(AtomIndex))`. Called by the GC subsystem to mark live atoms
  before sweep. At v0.1 the API is defined and compiles; it is not
  invoked because v0.1 has no GC pressure (no `dreamvm-gc` crate
  yet). The walker itself traverses `by_index`, calls `mark` for
  entries with a live `gc_mark`.
- **Atom-creation rate limiter** -- `cap: u32` enforced at intern
  time. Default cap: 1 048 576 (matching OTP's `+t` atom table limit).
  Configurable up to 16 777 216 (the 24-bit index ceiling). When cap
  is exceeded: returns `AtomTableError::CapExceeded` (structured
  error); does not panic; does not crash the VM.
- **Latin-1 and UTF-8 hashing path** -- `intern` accepts `&str`
  (UTF-8). A separate `intern_latin1(bytes: &[u8])` path handles
  OTP-compat Latin-1 atoms (encoded as 0xC2/0xC3-led 2-byte UTF-8
  sequences for codepoints 0x80-0xFF; collapses to canonical form
  before hashing, matching BEAM's hashpjw Latin-1 clutch behavior).
  Cross-node atom encoding via ETF is correct because both nodes
  intern the same canonical name.
- **`pub struct TenantId(u32)` newtype** -- per-tenant partitioning
  hook. At v0.1 the only valid value is `TenantId(0)` (the sentinel).
  `AtomTable::new()` accepts a `TenantId`; calls with `TenantId(0)`
  give the single global table. The multi-tenant dispatch machinery
  (per-process tenant tag, per-tenant cap enforcement, cross-tenant
  atom scoping) lands at v0.5+ when the TenantId infrastructure ships.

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

- **Full multi-tenant atom partitioning.** `TenantId` newtype ships
  at v0.1 as a `(0)` sentinel; per-tenant table dispatch, per-tenant
  cap enforcement, and cross-tenant atom scoping land at v0.5+.
  *Engineering reason:* multi-tenant partitioning requires the v0.5
  TenantId infrastructure (per-process tenant tag in `dreamvm-process`,
  sandbox policy hooks in `dreamvm-sandbox`); neither exists before
  v0.5. The sentinel reserves the API surface without blocking v0.1.
- **Lock-free read path for `by_name`.** v0.1 uses per-shard rwlocks
  for both reads and writes. A true lock-free read path (RCU or
  epoch-based reclamation) lands at v0.2 alongside the sharded
  locking improvements. *Engineering reason:* lock-free reclamation
  requires the v0.2 hazard-pointer or epoch infrastructure; v0.1
  does not need the throughput headroom (factorial is not read-
  bottlenecked on the atom table).
- **Concurrent / incremental GC marking.** The root walker API ships
  at v0.1; concurrent marking (spreading GC cost across mutator
  threads) is a v0.3 refinement. *Engineering reason:* concurrent
  marking requires the v0.2 process model and v0.3 GC scheduler;
  the stop-the-world walk is sufficient and correct for v0.1-v0.2.
- **Bulk-create fast path for module load.** Loading a large module
  creates many atoms in a burst. An optimized batch-insert path
  (lock the shard once, insert all module atoms, release) lands at
  v0.3+. *Engineering reason:* module load bulk-atom creation is not
  exercised until the full loader + interpreter pipeline exists at
  v0.2+; optimizing it before it appears in a profile is premature.

## Definition of done (v0.1)

- `AtomTable`, `AtomEntry`, `TenantId`, `AtomTableError` types
  defined and public.
- `intern`, `by_index`, `by_name` implemented and exercised by tests.
- Index recycling with 16-bit generation counter implemented; `intern`
  pops from `free_indices` before allocating a fresh index.
- `walk_roots` API defined and compiles; not wired to a GC caller.
- Atom-creation cap enforced in `intern`; `CapExceeded` variant
  reachable and tested.
- Latin-1 intern path (`intern_latin1`) implemented; canonical
  UTF-8 collapse tested against a curated OTP-derived expected (see
  Test strategy below).
- Real-fixture tests: intern N atoms, simulate GC by manually
  incrementing generation and pushing to `free_indices`, verify
  generation counter prevents ABA (stale `AtomIndex` returns `None`
  from `by_index`; fresh intern reuses slot with bumped generation).
- Differential oracle: the following scenarios match curated OTP-
  derived expected values:
  - `intern("foo")` twice returns the same `AtomIndex`.
  - After a simulated recycle of `"foo"`'s slot, `intern("foo")`
    returns an `AtomIndex` with `generation == old_generation + 1`.
  - `intern` after cap exceeded returns `AtomTableError::CapExceeded`.
  - `intern_latin1` of the byte `0xE9` (Latin-1 'e' with acute)
    interns the same slot as `intern("\u{00e9}")`.
- Scope doc bumped to `Status: ready` after the release-readiness
  walk per ADR 0005.

## Performance budget

- **`intern` (existing atom, read path):** under 100 ns. Shard hash +
  shard read-lock acquire + hash-map lookup.
- **`intern` (new atom, write path):** under 1 us. Shard write-lock +
  hash-map insert + segmented-array write.
- **`by_index` lookup:** under 50 ns. Bounds check + segment pointer
  load + generation check.
- **`by_name` lookup:** under 100 ns. Same as `intern` read path
  without the insert branch.

Benchmarks live under `crates/dreamvm-atom-table/benches/`. Harness
is `criterion`. Workloads: single-threaded intern-existing (hot loop,
pre-warmed table), single-threaded intern-new (fresh atoms), single-
threaded by_index (warm cache), single-threaded by_name (warm cache).
Multi-threaded contention benchmarks are v0.2 work once the lock-free
read path lands.

## Test strategy

- **Constructed-input tests:** table invariants -- intern the same
  atom twice returns equal `AtomIndex`; `by_index(by_name("foo"))`
  round-trips; `by_index` of a stale generation returns `None`;
  `free_indices` depleted before sequential allocation; cap enforced.
- **Real-fixture tests:** intern atoms by name extracted from a
  committed `.beam` fixture (the `factorial` module from
  `dreamvm-test-fixtures`); verify each interned name round-trips
  via `by_index`; verify intern count matches atom literal count in
  the fixture.
- **Property tests:** ABA prevention over generated intern/recycle
  sequences. For any sequence of `intern` + simulated recycles,
  an `AtomIndex` captured before a recycle never returns a valid entry
  from `by_index` after the slot is reused (generation mismatch).
  Uses `proptest`.
- **Differential oracle:** Latin-1 / UTF-8 canonical form. A curated
  input set of Latin-1 byte sequences and their UTF-8 equivalents;
  oracle generated by `cargo xtask gen-atom-oracle`, committed under
  `crates/dreamvm-atom-table/tests/fixtures/`. Asserts that
  `intern_latin1(bytes)` and `intern(utf8_equivalent)` return equal
  `AtomIndex` values.

## Runtime stance

Sans-io. Pure data and algorithms. No `tokio`, `async-std`, `socket2`,
or `mio` dependencies; no async functions. Per ADR 0002, foundation
tier (layers 4-5).

## Dependencies

- `dreamvm-term` (workspace dep). `AtomIndex` type.
- `erly-symbols` (workspace dep). Canonical `AtomId` re-exports.

## Open questions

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
