# `dreamvm-core-heap`

Layer: 5 (depends on `dreamvm-core-word`).

## Purpose

`dreamvm-core-heap` owns the generational per-actor memory subsystem and core
term engines: category-attributed allocation (`OriginAlloc`), 4-phase Cheney
copying collection (`RegionOwner`, `OverflowScratch`), arbitrary-precision
integers (`bigint`), flat and HAMT maps (`flatmap`, `hamt`), binaries and
bit-syntax matching (`binary`, `bs_match`), OTP 29 total and arithmetic term
comparison (`compare`, `term_cmp`), cold resource custody (`cold_resources`),
and detached ETS storage with a compiled match-specification engine (`ets`,
`ets_full`).

## Scope

- **Category-attributed allocation (`origin_alloc`).** `OriginAlloc<C>` is a
  zero-sized `std::alloc::Allocator` tagging `Vec` and `Box` backing buffers to
  `Processes`, `Ets`, `Code`, or `Binary` (`OriginStats`), recording live bytes,
  peak bytes, and alloc/dealloc counts without global allocator hooks.
- **Generational region ownership and Cheney GC (`region`).** `RegionOwner`
  holds contiguous `Young`, `Old`, and shared `Literal` (`Arc<[RawWord]>`)
  spaces, `OffHeapBinTable`, and `bin_vheap` accounting. `HeapMut` uses
  `std::mem::DropGuard` transactional young allocation with mid-turn
  `OverflowScratch` fallback (`TAG_OVERFLOW`), `TurnRead<'a, 'turn>` branded
  read views, and 4-phase Cheney copying Minor GC (`collect_minor`) with
  survivor promotion and non-recursive DAG relocation.
- **FlatMaps and 32-way HAMTs (`flatmap`, `hamt`).** `FlatMap` + `KeyTuple`
  (`<= 32` entries) with `x86_64` safe SSE4.1 atom-key scanning
  (`find_atom_key_simd_sse41`), 1-slot `MapKeyIC`, and XMM
  `update_map_exact_raw`. Maps exceeding 32 keys promote seamlessly into
  32-way bitmap-compressed `HAMT` nodes (`popcnt`, `u32::lowest_one`,
  `u32::isolate_lowest_one`) with path-copy persistence and collision nodes.
- **Binaries and bit-syntax matching (`binary`, `bs_match`).** Inline
  `HeapBin` (`<= 64` bytes), shared `RefcBin` (`Arc<TrackedBinBox>` under
  `OriginAlloc<Binary>`), growable `WritableBin` (`bs_append`), zero-copy
  `SubBin` windows using `[u8]::subslice_range`, and 4-word inline
  `HDR_MATCH_CTX` (`bs_start_match_raw`, `bs_get_u8_raw`, `bs_get_u16_be_raw`,
  `bs_get_u32_be_raw`, `bs_test_tail_raw`).
- **Inline `BigInt` and OTP 29 comparison (`bigint`, `compare`, `term_cmp`).**
  Normalized inline `HDR_BIG_INT` base-`2^64` arithmetic with canonical `Small`
  (`i61`) demotion, Erlang truncated `div`/`rem`, two's-complement bitwise ops,
  and exact `f64` conversion. `compare` and `term_cmp` implement iterative,
  stack-bounded OTP 29 exact (`=:=`), arithmetic (`==`), and total term ordering
  (`Number < Atom < Reference < Fun < Port < Pid < Tuple < Map < Nil < List < Bitstring`).
- **Cold resources and `SPACE_DETACHED` ETS (`cold_resources`, `ets`, `ets_full`).**
  `ColdResourceTable` manages generational `HDR_COLD_HANDLE` slots for
  `ResourceArc<T>` and magic-reference payloads, with `catch_unwind`-contained
  `PendingFinalizerQueue` and call-scoped `BytePinSlab`. `ets` provides a
  16-shard `ShardedEtsSet`, and `ets_full` implements all four OTP table modes
  (`Set`, `OrderedSet`, `Bag`, `DuplicateBag`) in `SPACE_DETACHED` `DetachedRow`
  slabs with `update_element`, `update_counter`, key-bound `OrderedSet`
  continuations, and the `DirectMatchSpec` bytecode compiler and evaluator.

## Out of scope

### Out of domain

- **BIF dispatch ABI, `.beam` file decoding, process mailboxes, and scheduling.**
  Owned by `dreamvm-core-bif`, `dreamvm-core-code`, `dreamvm-core-actor`, and
  `dreamvm-core-exec`.
- **Global process-wide allocator installation.** Owned by the host binary under
  [ADR 0052](../decisions/0052-observe-vm-allocation-origins.md); this crate
  only attributes its own container allocations via `OriginAlloc<C>`.

### Deferred (with engineering reason)

- **Multi-word `HDR_EXTERNAL_ID` and `HDR_NATIVE_REC` GC layout entries.**
  `decode_header_layout` in `region.rs` currently handles 2-word `HDR_EXTERNAL_ID`
  and `HDR_LOCAL_REF`; extending it to 3- and 4-word 96-bit/5-word reference
  payloads and variable-length EEP-79 native records depends on wiring the
  `erly_bridge` remote constructors and ETF wire codec in the next integration
  step.
- **Direct ETF wire codec (`etf_wire`) and `BsCreateBin` multi-segment builder.**
  Waiting on `erly-etf` integration at the distribution/code boundary so a
  single pass writes directly into `HeapMut` without duplicating ETF tag tables.

## Runtime stance

`#![deny(unsafe_code)]`. All submodules except `origin_alloc.rs` carry
`#![forbid(unsafe_code)]`; `origin_alloc.rs` is the sole audited
`unsafe impl Allocator` module delegating 1:1 to `std::alloc::Global`.
Synchronous and sans-I/O.

## Verification

- `tests/origin_accounting.rs`: exact `OriginAlloc<C>` live/peak/zero-leak
  accounting across `Processes`, `Binary`, and `Ets`.
- `tests/oom_and_drop_containment.rs`: `DropGuard` transactional rollback and
  panic containment in `PendingFinalizerQueue`.
- `tests/hamt_collision_path_copy.rs`: `FlatMap -> HAMT` promotion, full-hash
  collisions, and path-copy immutability.
- `tests/bigint_and_compare_otp29.rs`: `BigInt` arithmetic/bitwise parity and
  OTP 29 total/arithmetic term ordering differentials against `erl`.
- `tests/cold_resources_and_ets_otp29.rs`: `ColdResourceTable`, 4-mode ETS,
  `update_counter`, and `DirectMatchSpec` differential parity against OTP 29.
