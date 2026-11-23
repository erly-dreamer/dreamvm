# `dreamvm-core-jit`

Layer: 8 (same-layer peer depending on `dreamvm-core-word`, `dreamvm-core-heap`, `dreamvm-core-code`, `dreamvm-core-actor`, and `dreamvm-core-exec`).

## Purpose

`dreamvm-core-jit` compiles `dreamvm-core-code`'s 64-bit `BytecodeStream` into
native host machine code using Cranelift, seals generated buffers behind a
strict W^X boundary (`safe_loader`), and executes compiled modules through
`JitEngine` with exact BEAM semantic parity against `dreamvm-core-exec`.

## Scope

- **Register-pinned Cranelift compiler (`compiler`).** `JitCompiler` lowers
  whole small modules or individual BEAM functions (`compile_module` /
  `compile_function`) into multi-function native artifacts containing a System V
  AMD64 `extern "C"` dispatcher (`entry_fn` at offset `0`, `fn(*mut ActorHot,
  *mut JitTurnCtx) -> RawOutcomePair` in `(rax, rdx)`) plus colocated
  single-entry `CallConv::Tail` fast native functions (`fast_F_k`, passing
  `(actor, ctx, packed_tops, packed_reds_ncd, x0, x1)` and returning
  `(ret_x0, young_top, y_top, reds)` in registers), linked in memory via PC-relative
  internal call relocation (`link_internal_relocs`) with zero unresolved
  external relocations. Intra-unit `BCall` sites invoke `fast_F_k` with direct
  native `call` / `ret` instructions (preserving CPU Return Address Stack
  prediction and pushing packed 16-byte `CallFrame` records into
  `ctx.call_frames_ptr` before the call), capping OS thread stack recursion at
  `MAX_NATIVE_CALL_DEPTH` (`64`) and unwinding back to `entry_fn`'s flat
  `CallFrame` loop above `64` frames so arbitrarily deep BEAM recursion stays
  stack-bounded. The compiler pins `young_top`, `y_top`, `reds`, and
  demand-driven per-unit `X[0..pinned_x_count]` (`1..=6`) plus XMM `FR[0..15]`
  (materialized only when `uses_floats` holds; `X6..` are addressed directly in
  the scheduler's `XRegFile`, whose live window a native cross-module call
  widens to the callee's registers). It uses branchless `space_ptrs[(w & 0x18)]`
  direct loads across `Young`, `Old`, and `Literal`, forward `KnownRegType`
  lattice propagation across `X[0..15]` (with DAG meet at block headers,
  intra-basic-block `Y[0..7]` preservation across calls, and `.beam`
  `"Type"`-chunk `InsnTypeHints` refinement) plus `x_unboxed_fr` XMM float
  forwarding to elide redundant tag/header/arity guards and `HDR_FLOAT` heap
  reloads, intra-block
  verified heap slack (`block_verified_slack` from `BTestHeap`/`BAllocate`) to
  skip redundant `young_limit` checks on following `Young` bump allocations,
  scoped `BReturn` dispatch (inline compare chains for units with up to 4
  call-return sites), inline `i61` overflow arithmetic (`BAdd`/`BSub`/`BMul`/
  `BDiv`/`BRem` plus `BBsl`/`BBsr` for shifts `0..58`), inline guard and scalar
  BIFs (`self/0`, `node/0`, `hd/1`, `tl/1`, `tuple_size/1`, `map_size/1`,
  `byte_size/1`, `bit_size/1`, `element/2`), inline canonical external list BIFs
  (`erlang:'++'/2` and `lists:reverse/2` for 0- and 1-cell fast cases backed by
  slice-level `rt_fast_ext_bif`), multi-key (`1..=8`) `BGetMapElements` and
  `BHasMapFields` (`MapKeyIC` fast path and direct `rt_map_get` loop with exact
  OTP 29 partial-write order), single-key `BPutMapExact` (`rt_put_map_exact_1`),
  selective-receive fast paths (`BRecvMarker` via `rt_recv_marker`, `BLoopRec`
  via `rt_loop_rec`, inline `BLoopRecEnd` cursor step + reduction yield, and
  `BRemoveMessage` via `rt_remove_message` when `seq_trace` is inactive),
  inline and multi-segment fused `BsMatch` (`BsStartMatch4` over
  `HDR_HEAP_BIN`/`HDR_REFC_BIN`/`HDR_SUB_BIN` with single-owner in-place
  `HDR_MATCH_CTX` reuse across both `same_reg` and `X0 -> Xn` recursive loops,
  basic-block multi-segment `FusedBsRun` lowering across `BBsStartMatch4` +
  `BBsGetPos` + `BBsTestTail` + aligned and unaligned `1..=59`-bit
  signed/unsigned big/little-endian `BsGetInteger2` + `EqBits` + `MatchString` +
  `Skip` with `ctx.cached_bin_word` O(1) root-binary lookup, single bounds check,
  batched `bswap` window loads, and atomic clause-rollback cursor commit,
  `BsGetBinary2` for `unit` 1 or 8 including inline `<= 64`-byte `HDR_HEAP_BIN`
  copy and `> 64`-byte `HDR_SUB_BIN` slices, and `BBsGetPos`/`BBsSetPos`/
  `BBsSkipBits2`), closures (`BMakeFun3`, `BCallFun`
  loading dynamic `fun_entry_id` from `JitTurnCtx`/`JitModView`),
  position-independent compound `SPACE_LITERAL` loads via `ctx.root_lits_ptr`,
  `Catch`/`Try` exception landing paths, intra-module `BCallOnly` tail loops,
  and `DenseInt` `br_table` plus `SortedWord` / `BSelectTupleArity`
  binary-search jump trees. Reductions are charged at calls and loop backedges,
  never at `BReturn`.
- **Tier-1 open-world `.text` AOT object compiler (`aot`).**
  `compile_module_aot_object` (`#![forbid(unsafe_code)]`) validates immediate
  atom coverage against a deterministic `FrozenAtomBase` and lowers a
  `CodeModule` via `cranelift-object` into relocatable PIC `.o` bytes
  (`AotCompiledObject` + `AotModuleMeta`) containing 16-byte-aligned exported
  `entry_symbol` and colocated `CallConv::Tail` `func_fast_symbols` with zero
  stackmaps, zero unexpected traps, and zero baked runtime `LiteralPool` or
  `fun_entry_id` constants. `bind_static_aot_module` and
  `JitEngine::register_static_aot` verify `beam_sha256` and publish linked
  `.text` addresses via `StaticNativeArtifact` with zero `mmap` syscalls and
  full open-world `code:load_binary/3` `ModuleEpoch` hot-reload invalidation.
- **Zero-Stackmap Pre-Callout Sync (`helpers`).** Before invoking any
  `extern "C"` helper in `JitHelperTable` (`JIT_HELPERS`), generated code
  flushes pinned `ActorHot` fields so `collect_minor_all` inspects only safe
  Rust slices without Cranelift stackmaps or pointer-walking ABI frames.
  `refresh_raw_views` grows `call_frames` (`CALL_FRAME_SLACK = 128`) and
  `catch_frames` slack only when needed, `rt_call_ext`, `rt_fast_ext_bif`, and
  `rt_call_bif_site` run cacheable `CoreBifRegistry` and list BIF calls
  (including tail-called BIFs and `save_calls` ring recording) directly without
  `with_synced_env` and refresh `space_ptrs` only if heap backing pointers
  moved, 16-byte-aligned `ExportIC::target_rx_ptr` entries carry 2-bit ABI tags
  (`EXPORT_IC_RX_FAST_TAG` for `CallConv::Tail` fast entries and
  `EXPORT_IC_RX_SYSV_TAG` for `SystemV` `entry_fn`), and helpers signal guard
  failure, intra-module jumps, or turn exit using `ERR_SENTINEL_TAG` (`0x7D`)
  values in `rax`.
- **Audited W^X and linked-`.text` native loader (`safe_loader`, [ADR 0053](../decisions/0053-execution-word-integer-native-product.md)).**
  `SealedNativeArtifact::seal_wx` and `StaticNativeArtifact::from_linked_text`
  (under 250 lines total in `safe_loader.rs`) enforce the native execution seam:
  `seal_wx` rejects empty buffers, artifacts exceeding `MAX_ARTIFACT_BYTES`
  (`4 MiB`), any external relocations, any hardware traps, and any stackmaps,
  copies bytes into anonymous `MmapMut`, transitions to `PROT_READ | PROT_EXEC`
  (`make_exec`) before any call, and bounds-checks `entry_offset` on
  `enter_jit_module`; `StaticNativeArtifact` validates non-null, 4-byte-aligned
  static `.text` function pointers for `enter_static_module`.
  Before calling `seal_wx` (and in `aot`), the compiler filters out Cranelift's
  static x64 `idiv` trap metadata (`INTEGER_DIVISION_BY_ZERO` and
  `INTEGER_OVERFLOW`), which are unreachable because inline `BDiv`/`BRem` guard
  `rhs != 0` and operate on sign-extended `i61` operands; all other trap codes
  remain fail-closed rejected.
- **Cross-module `ExportIC` native calls, per-function compilation, and OSR (`JitEngine`, `SharedJitEngine`).**
  Compiles and caches `SealedNativeArtifact` instances per `mod_id` for small
  modules up to `JIT_WHOLE_MODULE_LIMIT` (`512` instructions, preserving
  zero-frame SSA jumps across intra-module mutual recursion) and per
  `(mod_id, func_idx)` for larger modules of any total size (`lists`, `string`,
  `erl_eval`, `json`, `Elixir.Enum`, `Elixir.Jason.*`, and `unicode_util`),
  dispatches cross-module `24`-byte `ExportIC` native calls with `ModuleEpoch`
  hot-reload invalidation and intra-module cross-function calls through
  `CodeModule::func_jit_slots`, reuses one `JitTurnCtx` in place across
  intra-turn `RAW_KIND_MODULE_SWITCH` transitions without rebuilding module
  views or saving/reloading extended X registers, and promotes hot units from
  interpreter execution via lock-free `FuncJitSlot` warmup (`hotness >= 256`
  across weighted function entries and loop backedges, suppressed while OTP
  `init` boot is in progress) with mid-turn OSR claim and re-entry on
  backward jumps.
  A single function over `JIT_UNIT_INSN_LIMIT` (`8,192` loaded instructions)
  stays interpreted (`admits_function` returns `false` and `compile_function`
  returns `JitCompileError::NotAdmitted`).
  A module loaded with line-breakpoint instrumentation (`+D`, see
  `dreamvm-core-code`) is never tiered up: its `debug_line` sites make the
  `erts_internal:breakpoint/4` call in the interpreter, so it stays
  interpreted. Modules loaded without `+D` carry no sites and tier up as usual.
  Likewise, no process runs JIT code while a breakpoint that acts on every
  process's calls exists (`meta`, `call_count`, or an `erts_debug:breakpoint/2`
  mark): the interpreter's call seams hit those breakpoints.
  `SharedJitEngine` compiles every claimed module or function lock-free on its
  background `dream-jit` and `dream-jit-fast` (`<= 512`-instruction fast-lane)
  worker threads, never on a scheduler thread: a compile can last far longer
  than a time slice, and every process on that scheduler, its timers included,
  would wait for it. Turns keep interpreting until the native entry pointer is
  published into `module_rx_entry_ptr` or
  `func_jit_slots[func_idx].rx_entry_ptr`; `compiled_module_count` waits for
  queued compiles to finish.

## Out of scope

### Out of domain

- **`.beam` parsing, bytecode lowering, and `CodeServer` module registration.**
  Owned by `dreamvm-core-code` (Layer 6).
- **Cross-scheduler process management, mailboxes, and drivers.** Owned by
  `dreamvm-core-actor` (Layer 7) and `dreamvm-core-exec` (Layer 8).

### Deferred (with engineering reason)

- **CLI static link integration (`dreamvm build` AOT linking).** `dreamvm-core-jit`
  emits relocatable `.o` objects (`compile_module_aot_object`) and binds linked
  `.text` symbols (`StaticNativeArtifact`, `bind_static_aot_module`); wiring CLI
  package builds to emit and link `.o` archives belongs to `dreamvm-cli`.

## Runtime stance

`#![deny(unsafe_code)]`. `compiler.rs`, `helpers.rs`, and `aot.rs` carry
`#![forbid(unsafe_code)]`; `unsafe` is confined exclusively to `safe_loader.rs`
for `memmap2` RX sealing, static `.text` pointer validation, and the
bounds-checked `extern "C"` function-pointer call seam. Generated code runs
synchronously on the scheduler thread; runtime JIT compiling happens on the
engine's `dream-jit` threads.

## Verification

- `tests/safe_loader_wx_and_faults.rs`: verifies fail-closed rejection of
  empty, oversized, relocating, trapping, or stackmap-bearing code buffers and
  out-of-bounds entry offsets, plus W^X RX sealing.
- `tests/aot_object_and_hot_reload.rs`: verifies `compile_module_aot_object`
  `.o` symbol/section/alignment layout, zero undefined imports, linked `.text`
  `StaticNativeArtifact` execution across shifted `LiteralPool`/`fun_entry_id`
  offsets, cross-module `FastFunc` GC pointer restoration, and open-world hot
  reload (`v1` `.text` AOT -> `v2` `.beam`) against `erl`.
- `tests/i61_interval_boundary_proofs.rs`: verifies exact `SMALL_MIN..=SMALL_MAX`
  boundary arithmetic and `BigInt` promotion parity across JIT and interpreter.
- `tests/jit_beam_differential_parity.rs` and
  `tests/jit_wave3b_bsmatch_export_ic_tierup.rs`: run real OTP 29 `.beam`
  fixtures (including fused multi-segment `BsMatch` aligned/unaligned packet
  headers and rollback cursor restoration) through both `JitEngine` and
  `dreamvm-core-exec`, asserting identical results, exceptions, and `erl` parity.
