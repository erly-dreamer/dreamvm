# `dreamvm-core-bif`

Layer: 5 (`11` in `crates/xtask/src/check_layers.rs`; depends only on
`dreamvm-core-word`, `dreamvm-core-heap`, `erly-symbols`, and `inventory`).

## Purpose

`dreamvm-core-bif` provides DREAM's zero-`dyn`, register-returned BEAM BIF
calling convention (`BifCtx<'call>`, `BifVal<'call>`, `BifRet<'call>`), the
core BIF dispatch table (`CORE_BIF_TABLE`) plus `inventory`-collected
`CoreBifTableContribution` slices from higher-layer stdlib crates, inline-cached
BIF slot identifiers (`Bif1Id`, `Bif2Id`, `Bif3Id` backing `BifIC`), and the
zero-copy Rustler `0.37.4` NIF compatibility bridge (`nif_rustler_bridge`). It
sits immediately above `dreamvm-core-heap` with no compression, math, or
text-search crate dependencies so BIFs and NIFs allocate directly into the
caller's `Young` heap without intermediate `OwnedTerm` staging.

## Scope

- **Single-register BIF ABI (`BifRet<'call>`, `BifVal<'call>`, `BifCtx<'call>`).**
  `BifVal<'call>` carries an invariant `'call` lifetime brand over `RawWord`.
  `BifRet<'call>` is an 8-byte `#[repr(transparent)]` value returned in `rax`
  with zero `sret` spills, packing compact `BifErr` error codes (`BadArg`,
  `BadArity`, `BadMap`, `BadKey`, `SystemLimit`) alongside `ERR_SENTINEL_TAG`
  (`0x7D`). `BifCtx<'call>` exposes `split_young_for_write`, direct register/stack
  `extra_reds: u32` accounting (`charge_bytes`, `charge_items`, `charge_work`),
  per-VM opaque `file_subsystem` and `socket_subsystem` handles, and core
  fast-path primitives (`bif_hd`, `bif_tl`, `bif_ok_tuple`,
  `bif_update_map_exact`, `bif_sub_binary_slice`, `bif_bs_get_u32_be`,
  `bif_ws_mask_xor4`). A BIF's heap carries the version of its literal snapshot (`HeapMut::lit_version`), so a
  lookup that hands out a newer literal asks the owner to adopt a newer snapshot.
  `RegionOwnerBifExt::with_bif_ctx_below` opens the context with its heap cut
  off above a process's stack and redzone, so a result that does not fit there
  spills, as OTP's `HAlloc` sends it to a heap fragment.
- **Static BIF dispatch registries, `BifIC` targets, hook slots, and adaptive
  reduction slots (`registry`, `yielding`).** `CoreBifRegistry`,
  `CoreBifTableContribution`, `BifDeclaration`, and
  `Bif1Id`/`Bif2Id`/`Bif3Id` provide zero-`dyn` typed dispatch for core
  `erlang`, `lists`, `maps`, `ets`, and `persistent_term` (`persistent_term_bifs`)
  BIFs alongside contributed stdlib tables registered via
  `inventory::collect!(CoreBifTableContribution)`. Pluggable
  `register_etf_zlib_codec` (`EtfZlibCodec`) and `register_core_yielding_hooks`
  (`CoreYieldingHooks`) allow higher-layer `dreamvm-bif-stdlib` to supply
  safe `zlib-rs` ETF `[compressed]` codecs and large-input cooperative chunked
  walkers (`yielding_lists`, `yielding_maps`, `yielding_iodata`,
  `yielding_binary`, `oracle_bifs`, `erts_debug`) while keeping compact safe
  inline fallbacks when `dreamvm-bif-stdlib` is not linked.
  Each registered slot across static, contributed, inventory, dev-reload, and
  external tables owns a `64 B`-aligned `AdaptiveBifSlot`
  tracking `(base_cost, per_kb_cost)` over shallow `O(1)` argument byte-weights
  (`shallow_args_byte_weight`, `compute_adaptive_reds`), exponential cold-start
  `warmup_stage` (`0..=8`), `12.5%` steady-state write deadbands, 2-sample
  `> 4x` jump confirmation, bidirectional EWMA decay, `overrun_count`, and
  hysteresis-gated `FairnessWarningNotice` latches, exposed read-only via
  `AdaptiveBifStats`, `CoreBifRegistry::adaptive_stats`, and
  `CoreBifRegistry::all_adaptive_stats`. The `persistent_term` BIFs retire a replaced or erased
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
- **Extended stdlib, `erts_debug`, and cooperative chunked walkers.**
  Owned by [`dreamvm-bif-stdlib`](dreamvm-bif-stdlib.md) (Layer 6), registered
  via `CoreBifTableContribution`, `EtfZlibCodec`, and `CoreYieldingHooks`,
  keeping `flate2`, `libm`, and `memchr` out of `dreamvm-core-bif`.
- **`CORE_BIF_TABLE` fallback hooks and `CANONICAL_BIFS`.** `CoreYieldingBif`
  continuation infrastructure (`yield_core_bif`) and `CoreBifRegistry::declines_to_erlang`
  live here while bulk cooperative walkers (`yielding_lists`, `yielding_maps`,
  `yielding_iodata`, `yielding_binary`, `oracle_bifs`, `erts_debug`) live in
  `dreamvm-bif-stdlib`. `CANONICAL_BIFS` serves `erlang:is_builtin/3` only.
- **Pending distribution entries (`dist_entries`).** The per-VM state behind
  `erts_internal:new_connection/1` and `abort_pending_connection/2`: a node's
  entry is idle or pending under a connection id, and a dist handle
  `{ConnId, Ref}` resolves against it. The state lives in the VM's
  `NodeIdentityTable` (reached through its atom table), so it ends with the
  VM. The `dist_ctrl_*` BIFs in `dreamvm-bif-stdlib` read the same table.
- **Zero-cost Rustler `0.37.4` bridge (`nif_rustler_bridge`).** Implements
  Rustler-compatible `Env<'a>`, `Term<'a>` (16-byte `Copy`), `OwnedEnv`
  (backed by a `SPACE_DETACHED` `DetachedArena`), `NewBinary`,
  `OwnedNifBinary`, `ResourceArc<T>`, `Encoder`/`Decoder`, `TermType`,
  `NifError`, and `erlang:phash2` via `erly_symbols::term_hash` directly over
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


## Runtime stance

`#![forbid(unsafe_code)]`. Synchronous, sans-I/O BIF/NIF execution within an
active actor turn.

## Verification

- Unit tests in `src/lib.rs` and `src/registry.rs` verify `BifRet` register
  size (`8` bytes), `ERR_SENTINEL_TAG` encoding, core BIF fast paths, and
  dispatch table lookups.
- Integration tests in `tests/native_bif_surface_otp29.rs` and
  `tests/nif_rustler_bridge_otp29.rs` verify `CoreBifEnv`, `term_ops`,
  `CoreYieldingBif` continuations, Rustler `Term<'a>` round-trips, `OwnedEnv`
  cross-heap messaging, `NewBinary` / `SubBin` slicing, `ResourceArc<T>`
  lifecycle and finalization, and `phash2` parity against OTP 29.
