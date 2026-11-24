# `dreamvm-core-heap`

Layer: 5 (depends on `dreamvm-core-word`).

## Purpose

`dreamvm-core-heap` owns the generational per-actor memory subsystem and core
term engines: category-attributed allocation (`OriginAlloc`), single-pass
Cheney copying collection (`RegionOwner`, `OverflowScratch`), arbitrary-precision
integers (`bigint`), flat and 32-way HAMT maps (`flatmap`, `hamt`), binaries,
multi-segment bit-syntax construction, and bit-syntax matching (`binary`,
`bs_create`, `bs_match`), BEAM total and arithmetic term comparison (`compare`,
`term_cmp`), physical layout sizing (`term_size`), flat cold resource custody
(`cold_resources`), detached ETS storage with a compiled match-specification
engine (`ets`, `ets_full`, `match_spec`), and zero-AST streaming External Term
Format (`etf_wire`) wire encoding and decoding.

## Scope

- **Category-attributed allocation and isolate quotas (`origin_alloc`, `quota`, `clock`).**
  `OriginAlloc<C>` is a zero-sized `std::alloc::Allocator` tagging `Vec` and
  `Box` backing buffers to `Processes`, `Ets`, `Code`, or `Binary`
  (`OriginStats`), recording live bytes, peak bytes, and alloc/dealloc counts
  without global allocator hooks. When a thread enters an
  `IsolateQuotaAccount` scope (`with_isolate_quota`), `OriginAlloc<C>` also
  enforces per-isolate `IsolateMemoryQuota` ceilings across heap words,
  off-heap binaries, ETS tables/bytes, live processes, and mailbox depth
  (`ExhaustionPolicy::RaiseSystemLimit` or `TerminateIsolate`) without aborting
  the host OS process. `ClockEntropyRealm` scopes virtual or quantized clocks
  and deterministic `SplitMix64` entropy per isolate.
- **Global literal pool (`literal_pool`).** `LiteralPool` is one VM's
  `SPACE_LITERAL` arena: every module's literals and every `persistent_term`
  binding, each one self-contained block addressed by plain index. Snapshot
  restores back the initial arena with zero-copy `.rodata` (`LiteralSnapshot::from_static_words`)
  or shared `Arc<[RawWord]>` (`LiteralPool::from_boot_snapshot`), materializing
  an owned copy-on-write `ArenaWords` buffer only if a runtime module load or
  `persistent_term:put/2` mutates the pool after restore. Readers hold
  immutable `LiteralSnapshot`s, each carrying the pool version it was published
  at; a heap moves only to a newer one (`adopt_literals`, or `refresh_literals`,
  one atomic load per turn). Publication is lazy (`covering`), coalescing
  multiple module loads between turns. Retired blocks wait in a FIFO release
  queue (`take_notifications`) until `switch_area` reclaims them; immediate
  bindings bypass the collector (`release_now`). Freed ranges merge with free
  neighbours and are reused best-fit, shrinking the arena at the tail and
  dropping retired cold-handle carriers. `release_hazards` identifies stale
  snapshot pointers on in-flight messages so receivers copy affected words out
  of the message's own snapshot.
- **Copy-literals collection (`literal_release`).** `references_literal_area`
  walks live roots rather than dead heap garbage. `copy_literal_area`, after a
  full sweep, copies live references into the retiring area onto `old`, sharing
  copies among referrers and turning large inline pool binaries back into
  shared `RefcBin`s (`LiteralBinCache`). `copy_message_literals` rescues
  retiring literals in unread messages onto the receiver heap.
  `shift_literal_block` relocates a block built from index `0` to its pool base.
- **`persistent_term` table (`persistent_term`).** `CorePersistentTermTable`
  copies each binding's key and value into a pool block (preserving runtime
  sharing and storing large binaries inline). `get/1,2` return the stored
  literal directly; `get/0` returns fresh pairs with shared values. Callers
  with an older snapshot read through a covering snapshot and adopt it when the
  heap scope ends (`HeapMut::request_literals`). `info/0` reports DREAM's
  physical entry count and `table_bytes + pool_bytes` without walking terms on
  `put/2`. `app_env::AppEnvTable` provides the fallback `{App, Key}` table.
- **Generational region ownership and zero-alloc Cheney GC (`region`).**
  `RegionOwner` holds contiguous `Young` (with lazy `spare_young`, `0 B` until
  first collection), `Old` (`OldSpace::StaticBorrowed(&'static [RawWord])` for
  zero-copy `.rodata` boot snapshots, `OldSpace::SharedSlice(Arc<[RawWord]>)`
  for in-memory snapshot images, or `OldSpace::Owned(ProcWordVec)` after a major
  collection promotes into a writable heap), and shared `Literal` (`LiteralSnapshot`) spaces,
  inline `group_leader` and lazy `process_dict` (`0 B` until first `put/2`),
  `OffHeapBinTable`, `ColdCustodyTable`, and truthful physical byte/word
  accounting (`allocated_words`, `total_heap_words`, `bin_vheap_young`,
  `bin_vheap_old`). `HeapMut` exposes `old` as a read-only slice (`&[RawWord]`)
  so cursor-mutating bit-syntax `MatchLoc::Old` contexts promote onto `young` on
  step, and `validate_no_match_ctx_in_old_slice` enforces zero `HDR_MATCH_CTX`
  headers in compacted snapshot `SPACE_OLD` slices. `HeapMut` provides `std::mem::DropGuard` transactional
  young allocation with mid-turn `OverflowScratch` spill (`TAG_OVERFLOW`) and
  `TurnRead<'a, 'turn>` branded read views. Single-pass zero-alloc root-visitor
  collection (`collect_minor_visit`, `collect_full_visit`,
  `collect_hibernate_visit`, plus slice wrappers) evacuates live data in place
  without temporary root vectors, evacuates contiguous `TAG_CONS` spines
  iteratively (`0` call-stack recursion and `0` second-pass Cheney scan on
  immediate/atom/PID/old/literal lists while preserving `TAG_FORWARD` DAG
  sharing and `young_mature_limit` tenuring), skips Cheney element scans on
  newly evacuated immediate-element `TAG_TUPLE` spans and scalar boxed headers,
  builds byte and word lists contiguously onto `Young` in forward memory order
  (`alloc_byte_list`, `alloc_word_list`, spilling cleanly to `OverflowScratch`),
  promotes survivors across generations, collects off-heap binaries by real
  `bytes.len()`, and avoids `shrink_to_fit` thrash unless hibernating.
- **FlatMaps and 32-way `popcnt` HAMTs (`flatmap`, `hamt`).** `FlatMap`
  (`<= 32` entries) stores `[header, keys_tuple, V1..Vn]` with shared key
  tuples across updates, single-sort stack-buffered construction (`[RawWord; 32]`
  in `alloc_flatmap_pairs_raw`), safe `#![forbid(unsafe_code)]` chunked atom-key
  scanning (`find_atom_key_fast`, auto-vectorizing 4-wide under `-C
  target-cpu=native` `avx2` and `aarch64`, alongside explicit
  `find_atom_key_simd_sse41`), 1-slot `MapKeyIC`, and XMM
  `update_map_exact_raw`. All-atom `FlatMap`s sort by `RawWord::atom(idx).0`
  ascending; non-all-atom `FlatMap`s sort by canonical `beam_cmp_in_heap(...,
  exact = true)`. Maps exceeding 32 keys promote into DREAM's 32-way
  bitmap-compressed persistent hash trie (`HDR_HAMT_NODE`, 5 hash bits per
  level, 13 levels plus collision leaves) keyed by zero-transcode
  `dream_map_hash64` (5-op `splitmix64` for immediates, direct LE word hashing
  for `HDR_HEAP_BIN` matching `HDR_REFC_BIN` and byte-aligned `HDR_SUB_BIN`
  with zero `Vec<u8>` allocations, distinct `-0.0` vs `+0.0` float hashes, and
  order-independent nested map hashing in `O(1)` Rust call stack).
  `hamt_insert_raw`, `hamt_update_existing_raw`, `hamt_remove_raw`, and
  `hamt_take_raw` path-copy through fixed `[RawWord; 33]` stack buffers with
  zero heap `Vec` allocations (including identical-value map sharing and
  `33 -> 32` stack-buffered `FlatMap` demotion). `HamtWalk`, `HamtBulk`, and
  `HamtMerge` provide sliced iteration (`erts_internal:map_next/3` with compact
  5-bit-per-level paths), 32-way bulk building, and 32-way structural merging.
- **Binaries, `BsCreateBin`, and bit-syntax matching (`binary`, `bs_create`, `bs_match`).**
  Inline `HeapBin` (`<= 64` bytes), shared `RefcBin` (`Arc<TrackedBinBox>` under
  `OriginAlloc<Binary>`), growable `WritableBin` (`bs_append`), zero-copy
  `SubBin` windows using `[u8]::subslice_range`, multi-segment `BsCreateBin`
  construction across integer, float, binary, and UTF-8/16/32 segments with
  explicit `MAX_BS_CREATE_BYTES` bounds, and 4-word inline `HDR_MATCH_CTX`
  (`bs_start_match_raw`, `bs_get_u8_raw`, `bs_get_u16_be_raw`,
  `bs_get_u32_be_raw`, `bs_test_tail_raw`).
- **Inline `BigInt`, comparison, and physical sizing (`bigint`, `compare`, `term_cmp`, `term_size`).**
  Normalized inline `HDR_BIG_INT` base-`2^64` arithmetic with canonical `i61`
  `Small` demotion, dedicated in-place 1-limb scalar multiplication directly
  into `heap.young` (`mul_bigint_by_u64_in_place`), in-place `heap.young`
  schoolbook multiplication (`< 32` limbs), slice-partitioned thread-local
  Karatsuba multiplication (`>= 32` limbs, zero recursive heap allocations,
  bounded idle retention), Erlang truncated `div`/`rem`, two's-complement
  bitwise ops, and exact `f64` conversion. `compare` and `term_cmp` implement iterative,
  stack-bounded BEAM exact (`=:=`), arithmetic (`==`), and total term ordering
  (`Number < Atom < Reference < Fun < Port < Pid < Tuple < Map < Nil < List < Bitstring`,
  including cross-node `(serial, number, node, creation)` PID ordering across
  local and external PIDs),
  borrowing `FlatMap` `(keys, vals)` slices directly with zero heap allocations.
  `term_size` (`dream_term_words`, `dream_terms_words`) counts DREAM's physical
  layout words directly from `decode_header_layout`.
- **Cold resources and flat custody (`cold_resources`).** `ColdResourceTable`
  and `SharedColdResourceTable` manage generational `HDR_COLD_HANDLE` slots for
  `ResourceArc<T>` (`KeepGuard` deferred finalization), `ResourceMonitor`
  registrations, magic-reference payloads, and first-class `NativeCallable`
  closures (`ColdKind::NativeCallable`, fenced cleanly on VM teardown), with
  `catch_unwind`-contained `PendingFinalizerQueue` and call-scoped `BytePinSlab`.
  Each `RegionOwner` owns a flat `ColdCustodyTable` backed by
  `Vec<CustodyEntry, OriginAlloc<Processes>>` (`0 B` when empty, linear scan up
  to 16 entries, Fibonacci-hashed open-addressed index above 16 entries, zero
  SipHash and zero per-entry vectors), marked, promoted, and swept during GC.
  `clock` provides the monotonic and system time primitives together with
  `ClockEntropyRealm` and `enter_virtual_clock_ns` scopes for deterministic
  simulation. `BootColdDescriptor` and the `BootColdSerializer` registry capture
  and rehydrate stateless or initializable boot handles (`MagicCounters`,
  `MagicAtomics`, `CompiledRegex`, `CompiledPattern`, `PrimBuffer`, and `Tty`)
  at their exact `(slot_idx, generation)` coordinates while failing closed on
  live OS descriptors, native callables, or arbitrary NIF resources.
- **ETS engines and match specifications (`ets`, `ets_full`, `match_spec`).**
  `ets` provides the `EtsRegistry` facade, and `ets_full` implements all four
  BEAM table modes (`Set`, `OrderedSet`, `Bag`, `DuplicateBag`) in
  `SPACE_DETACHED` `DetachedRow` slabs with `update_element`, `update_counter`,
  sharing-preserving `copy_shared_to_heap`, and resumable chunked select walks.
  `match_spec` is the single compiler and evaluator for ETS, tracing, and
  `erlang:match_spec_test/3`, combining `O(1)` `map_size` guard evaluation,
  `#![forbid(unsafe_code)]` `[RawWord]::as_chunks::<4>()` tuple-header/arity/key
  pre-filtering (`might_match_row`), and the layer-clean `CompiledMatchSpecAccel`
  hook (`MsIrSpec`, `register_match_spec_jit_compiler`, eager `ensure_jit_compiled`,
  and lazy hot tier-up at 64 row evaluations) so `dreamvm-core-jit` can execute
  structured head/guard/projection specs in sealed RX native code and fall back
  per row (`MS_JIT_FALLBACK_INTERP`) to the reference interpreter when needed.
- **Term printer (`term_printer`).** `render_term` formats BEAM terms over any
  `TermSource` for `erlang:display/1`, `erts_internal:term_to_string/1,2`,
  `erlang:fun_to_list/1`, and match-spec `{display, _}` diagnostics.
- **Zero-AST streaming ETF and distribution wire engine (`etf_wire`).**
  Single-pass `v131` External Term Format encoder and decoder operating directly
  over `TurnRead<'_, '_>`, `&HeapMut<'_>`, and `SPACE_DETACHED`
  `DetachedEtfSlab`s (`OriginAlloc<Processes>`), including 2048-slot
  `DIST_HEADER` `OutAtomCache` compression, 64 KiB `DFLAG_FRAGMENTS` streaming
  reassembly (pre-reserving clamped fragment capacity on `DIST_FRAG_HEADER` so
  multi-fragment messages avoid repeated growth copies), and sliced
  `EtfDecodeCursor` decoding without intermediate `erly_etf::Term` AST
  allocation.
- **Dual-lane virtual-actor snapshots (`grain_snap`).**
  `DREAM_GRAIN_SNAP_V1` packs pure-data actor state graphs into a
  self-contained `[RawWord]` fast lane (evacuating `SPACE_LITERAL` and
  `SPACE_OLD` subterms into `SPACE_YOUNG`, recording dynamic atoms above
  `frozen_atom_ceiling`, deduplicating `RefcBin` payloads, and framing with
  `code_blake3_hash` + Castagnoli `CRC32C`), with automatic `etf_wire`
  portable fallback for non-fast-lane terms (`HDR_CLOSURE`, `Pid`, `Port`,
  references, cold handles) and rolling code upgrades. `restore_grain_snapshot_v1`
  verifies `CRC32C`, word/object boundaries, `SPACE_YOUNG` pointer targets,
  `RefcBin`/`SubBin` bounds, and atom IDs in safe Rust before materializing
  into a target `RegionOwner` and re-keying any remapped dynamic-atom maps.

## Out of scope

### Out of domain

- **BIF dispatch ABI, `.beam` file decoding, process mailboxes, and scheduling.**
  Owned by `dreamvm-core-bif`, `dreamvm-core-code`, `dreamvm-core-actor`, and
  `dreamvm-core-exec`.
- **Distribution socket handshakes, EPMD registration, and TLS transport.**
  Owned by the distribution and node crates above the wire term codec.
- **Global process-wide allocator installation.** Owned by the host binary under
  [ADR 0052](../decisions/0052-observe-vm-allocation-origins.md); this crate
  only attributes its own container allocations via `OriginAlloc<C>`.

### Deferred (with engineering reason)

- **Extended 4- and 5-word `DFLAG_V4_NC` reference GC layout entries.**
  `decode_header_layout` in `region.rs` handles standard 2-word 96-bit
  `HDR_LOCAL_REF` and `HDR_EXTERNAL_ID` payloads; extending `RegionOwner`
  collection to wide 3- and 4-word `DFLAG_V4_NC` alias-pid-reference blocks
  awaits distributed alias-reference routing cutover at the node boundary.

## Runtime stance

`#![deny(unsafe_code)]`. All submodules except `origin_alloc.rs` carry
`#![forbid(unsafe_code)]`; `origin_alloc.rs` is the sole audited
`unsafe impl Allocator` module delegating 1:1 to `std::alloc::Global`.
Synchronous and sans-I/O.

## Verification

- `tests/origin_accounting.rs`: exact `OriginAlloc<C>` live/peak/zero-leak
  accounting across `Processes`, `Binary`, and `Ets` (including lazy
  `spare_young`).
- `tests/oom_and_drop_containment.rs`: `DropGuard` transactional rollback and
  panic containment in `PendingFinalizerQueue`.
- `tests/hamt_collision_path_copy.rs`: `FlatMap -> HAMT` promotion, 32-way
  64-bit collision nodes, and path-copy immutability.
- `tests/bigint_and_compare_otp29.rs` and `bigint::p10_mul_tests`: `BigInt`
  scalar in-place, schoolbook, Karatsuba, and bitwise parity plus total and
  arithmetic term ordering differentials against `erl`.
- `tests/cold_resources_and_ets_otp29.rs`: `ColdResourceTable`, 4-mode ETS,
  `update_counter`, and match-spec differential parity against OTP 29.
- Unit tests in `hamt`, `flatmap`, `region`, `binary`, `literal_pool`,
  `literal_release`, `persistent_term`, and `etf_wire`: binary hash parity
  across `HeapBin`/`RefcBin`/`SubBin`, 32-way HAMT removal invariants, lazy
  snapshot publication and literal release, physical memory reporting, and
  sliced ETF decoding.
- `tests/cold_custody.rs`: last-custody retirement, explicit retire then custody
  drop retiring once, minor/promotion/full GC sweeps, heap drop, heap-to-heap,
  detached-row and read-back carriers, and Rust-holder identity.
- `tests/grain_snap.rs`: `DREAM_GRAIN_SNAP_V1` fast-lane and `PortableEtf`
  round-trips, `SPACE_LITERAL`/`SPACE_OLD` evacuation, cross-VM delta-atom
  remapping across `FlatMap` and `HAMT`, forged/corrupt snapshot rejection, and
  sub-50 microsecond fast-lane restore latency.
