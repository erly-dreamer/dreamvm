# `dreamvm-core-bif`

Layer: 6 (depends on `dreamvm-core-word`, `dreamvm-core-heap`, and `erly-term-hash`).

## Purpose

`dreamvm-core-bif` provides DREAM's zero-`dyn`, register-returned BEAM BIF
calling convention (`BifCtx<'call>`, `BifVal<'call>`, `BifRet<'call>`), the
static core and extended stdlib BIF dispatch tables (`CORE_BIF_TABLE`,
`EXT_STDLIB_BIF_TABLE`), inline-cached BIF slot identifiers (`Bif1Id`,
`Bif2Id`, `Bif3Id` backing `BifIC`), and the zero-copy Rustler `0.37.4` NIF
compatibility bridge (`nif_rustler_bridge`). It sits between `dreamvm-core-heap`
and the `.beam` code/execution layers so BIFs and NIFs allocate directly into
the caller's `Young` heap without intermediate `OwnedTerm` staging.

## Scope

- **Single-register BIF ABI (`BifRet<'call>`, `BifVal<'call>`, `BifCtx<'call>`).**
  `BifVal<'call>` carries an invariant `'call` lifetime brand over `RawWord`.
  `BifRet<'call>` is an 8-byte `#[repr(transparent)]` value returned in `rax`
  with zero `sret` spills, packing compact `BifErr` error codes (`BadArg`,
  `BadArity`, `BadMap`, `BadKey`, `SystemLimit`) alongside `ERR_SENTINEL_TAG`
  (`0x7D`). `BifCtx<'call>` exposes `split_young_for_write` and core fast-path
  primitives (`bif_hd`, `bif_tl`, `bif_ok_tuple`, `bif_update_map_exact`,
  `bif_sub_binary_slice`, `bif_bs_get_u32_be`, `bif_ws_mask_xor4`). A BIF's
  heap carries the version of its literal snapshot (`HeapMut::lit_version`), so a
  lookup that hands out a newer literal asks the owner to adopt a newer snapshot.
  `RegionOwnerBifExt::with_bif_ctx_below` opens the context with its heap cut
  off above a process's stack and redzone, so a result that does not fit there
  spills, as OTP's `HAlloc` sends it to a heap fragment.
- **Static BIF dispatch registries and `BifIC` targets (`registry`, `stdlib_ext`).**
  `CoreBifRegistry`, `ExtStdlibBifRegistry`, `BifDeclaration`, and
  `Bif1Id`/`Bif2Id`/`Bif3Id` provide zero-`dyn` typed dispatch for `erlang`,
  `lists`, `maps`, `binary`, `ets`, `persistent_term` (`persistent_term_bifs`),
  and `erts_internal` (`map_next/3`) BIFs invoked by interpreter and JIT
  `BifIC` sites, alongside the Rustler scheduler-context TLS marker
  (`scheduler_thread`). The `persistent_term` BIFs retire a replaced or erased
  binding's literal block through `CorePersistentTermTable`; the scheduler sends
  the literal-area collector its notice after the BIF's turn.
- **Native sends in signal order (`turn_signals`).** A NIF's send from the
  calling process is that process's signal, and OTP keeps a process's signals
  to one receiver in order. The scheduler opens a `TurnScope` for each turn;
  inside it `send_in_order` queues the send, and every BIF return site in the
  interpreter and JIT (`take_turn_signals`) moves the queue into the turn's
  events at its place, so `exit(P, R)` and a trace-flag change before a NIF
  send to `P` arrive first. Outside a turn (a dirty NIF, a resource callback)
  the send leaves at once. A turn that ends with sends still queued trips a
  debug assertion.
- **`erts_debug` term BIFs (`erts_debug`).** `map_info/1`, `copy_shared/2`,
  `unaligned_bitstring/2` and `dist_ext_to_term/2` over the caller's heap,
  and the answers of an emulator without lock counting or an interpreter loop
  (`lcnt_*`, `interpreter_size/0`, `disassemble/1`). They register in
  `oracle_bifs`' table beside `same/2`, `flat_size/1` and `size_shared/1`.
- **BIFs that continue in Erlang code (`CompatNativeCall::trap_to`).** A BIF
  that OTP finishes in an Erlang function (`BIF_TRAP` to an export) returns
  `BifColdOutcome::Trap` with that function and its arguments; the runtime
  calls it through the export in the BIF's place, so it returns to the BIF's
  caller. A global `re:run/3` continues in `re:grun/3` this way.
- **Map BIFs that build in slices (`yielding_maps`).** `maps:from_list/1` and
  `maps:from_keys/2` over more than 32 elements, `maps:merge/2` when either
  map is a hash trie, and `maps:keys/1` and `maps:values/1` of a hash trie
  return a `CoreYieldingBif` continuation (`yield_core_bif`) that the runtime
  spreads across the caller's turns, as OTP's trapping map BIFs do. Each keeps
  the heap words it needs between slices in its roots and bills reductions
  per OTP's trap-driver iterations (`erl_map.c`): 15 a reduction for keys and
  values, 8 for merging (OTP's structural `hashmap_merge`, which reuses a
  subtree only one map has), and 40 for building. `from_list` and
  `from_keys` share OTP's validate-then-build path
  (`hashmap_from_validated_list`): they build in bulk, never one put at a
  time, and bill OTP's mean, twelve iterations a pair plus a random-pivot
  quicksort's `2 ln 2 * log2(n)` comparisons; OTP's own figure varies a few
  percent between runs because its pivots follow addresses.
  `erts_internal:map_next/3` over a trie seeks OTP's integer path with
  `HamtWalk` and reads one chunk, so maps:fold and iterators stay linear.
- **Pending distribution entries (`dist_entries`).** The per-VM state behind
  `erts_internal:new_connection/1` and `abort_pending_connection/2`: a node's
  entry is idle or pending under a connection id, and a dist handle
  `{ConnId, Ref}` resolves against it. The state lives in the VM's
  `NodeIdentityTable` (reached through its atom table), so it ends with the
  VM. The `dist_ctrl_*` BIFs in `dreamvm-bif-erlang` read the same table.
- **Zero-cost Rustler `0.37.4` bridge (`nif_rustler_bridge`).** Implements
  Rustler-compatible `Env<'a>`, `Term<'a>` (16-byte `Copy`), `OwnedEnv`
  (backed by a `SPACE_DETACHED` `DetachedArena`), `NewBinary`,
  `OwnedNifBinary`, `ResourceArc<T>`, `Encoder`/`Decoder`, `TermType`,
  `NifError`, and `erlang:phash2` via `erly-term-hash` directly over
  `BifCtx<'call>`, `ColdResourceTable`, and call-local pin pages.

## Out of scope

### Out of domain

- **Scheduler loops, process mailboxes, links/monitors, and I/O polling.** Owned
  by `dreamvm-core-actor` (Layer 7) and `dreamvm-core-exec` (Layer 8).
- **`.beam` module loading and `CodeServer` versioning.** Owned by
  `dreamvm-core-code` (Layer 6).
- **Proc-macro expansion for `#[bif]` and `#[rustler::nif]`.** Owned by the
  proc-macro crates outside the runtime layer graph.

### Deferred (with engineering reason)

- **Rich cold BIF outcome carrier (`BifErr::ColdOutcome` for exceptions,
  yields, and I/O traps) and `#[bif]` v1/v2 compatibility adapter.** Waiting on
  workspace graduation of `dreamvm-core-*` into `crates/` so `dreamvm-bif-*`
  crates and `dreamvm-bif-macro` can target the shared `BifCtx<'call>` surface
  in a coordinated cutover.

## Runtime stance

`#![forbid(unsafe_code)]`. Synchronous, sans-I/O BIF/NIF execution within an
active actor turn.

## Verification

- Unit tests in `src/lib.rs` and `src/registry.rs` verify `BifRet` register
  size (`8` bytes), `ERR_SENTINEL_TAG` encoding, core BIF fast paths, and
  dispatch table lookups.
- Integration tests in `tests/nif_rustler_bridge_otp29.rs` verify Rustler
  `Term<'a>` round-trips, `OwnedEnv` cross-heap messaging, `NewBinary` /
  `SubBin` slicing, `ResourceArc<T>` lifecycle and finalization, and
  `phash2` parity against OTP 29.
