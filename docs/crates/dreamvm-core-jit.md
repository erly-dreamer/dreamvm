# `dreamvm-core-jit`

Layer: 8 (same-layer peer depending on `dreamvm-core-word`, `dreamvm-core-heap`, `dreamvm-core-code`, `dreamvm-core-actor`, and `dreamvm-core-exec`).

## Purpose

`dreamvm-core-jit` compiles `dreamvm-core-code`'s 64-bit `BytecodeStream` into
native machine code using Cranelift, emits relocatable `.o` AOT objects for host
and cross-compilation targets, seals runtime JIT buffers behind a strict W^X
boundary (`safe_loader`), binds pre-linked `.text` symbols (`safe_aot_entry`),
and executes compiled modules through `JitEngine`, `SharedJitEngine`, and
`AotRuntimeEngine` with exact BEAM semantic parity against `dreamvm-core-exec`.

## Feature Flags

`dreamvm-core-jit` separates runtime execution from Cranelift compilation behind
three Cargo features (`default = ["jit", "aot-emit"]`):

- `aot-runtime`: builds `#![forbid(unsafe_code)]` `helpers` (`JitTurnCtx`,
  `BifHelperTable`, runtime ABI structures) and `runtime` (`AotRuntimeEngine`,
  `CompiledModule`, `bind_static_aot_module`) plus `safe_aot_entry`
  (`StaticNativeArtifact::from_linked_text`), pulling in zero `cranelift-*` or
  `memmap2` crates and issuing zero runtime `PROT_EXEC` or `mmap` syscalls.
- `jit`: enables `aot-runtime`, `compiler` (`JitCompiler`, `JitEngine`,
  `SharedJitEngine`), `perf_jit` (`PerfJitProfiler`), and W^X `safe_loader`
  (`SealedNativeArtifact::seal_wx` over `memmap2` + `cranelift-native`, without
  requiring `cranelift-object`).
- `aot-emit`: enables `aot-runtime`, `compiler` IR lowering, and `aot`
  (`compile_module_aot_object` over `cranelift-object` and `target-lexicon` for
  host or cross-target ELF/Mach-O/COFF emission, without requiring `memmap2` or
  `cranelift-native`).

## Scope

- **Register-pinned Tier-1 and Tier-2 Cranelift compiler (`compiler`).**
  `JitCompiler` lowers whole small modules or individual BEAM functions
  (`compile_module` / `compile_function`) into multi-function native artifacts
  containing a target-native `extern "C"` dispatcher (`entry_fn` at offset `0`,
  `fn(*mut ActorHot, *mut JitTurnCtx) -> RawOutcomePair`, selecting
  `CallConv::AppleAarch64` on Apple Silicon Darwin/iOS and `CallConv::SystemV`
  on Unix `x86_64` and Linux/BSD `aarch64` via `target_call_conv`) plus colocated
  single-entry `CallConv::Tail` fast native functions (`fast_F_k`, passing
  `(actor, ctx, packed_tops, packed_reds_ncd, x0, x1)` and returning
  `(ret_x0, young_top, y_top, reds)` in registers), linked in memory via
  PC-relative internal call relocation (`link_internal_relocs`, supporting both
  `x86_64` `Rel32` and `aarch64` `Arm64Call` `BL imm26` branches) with zero
  unresolved external relocations. Intra-unit `BCall` sites invoke `fast_F_k`
  with direct native `call` / `ret` instructions (preserving CPU Return Address
  Stack prediction and pushing packed 16-byte `CallFrame` records into
  `ctx.call_frames_ptr` before the call), capping OS thread stack recursion at
  `MAX_NATIVE_CALL_DEPTH` (`64`) and unwinding back to `entry_fn`'s flat
  `CallFrame` loop above `64` frames so arbitrarily deep BEAM recursion stays
  stack-bounded. The compiler pins `young_top`, `y_top`, `reds`, and
  demand-driven per-unit `X[0..pinned_x_count]` (`1..=6`) plus hardware FP
  registers `FR[0..15]` (materialized only when `uses_floats` holds; `X6..` are
  addressed directly in the scheduler's `XRegFile`, whose live window a native
  cross-module call widens to the callee's registers). It uses branchless
  `space_ptrs[(w & 0x18)]` direct loads across `Young`, `Old`, and `Literal`,
  forward `KnownRegType` lattice propagation across `X[0..15]` (with DAG meet at
  block headers, intra-basic-block `Y[0..7]` preservation across calls, and
  `.beam` `"Type"`-chunk `InsnTypeHints` refinement), unchecked `@safe_to_elide`
  fast paths on `tuple_size/1`, `map_size/1`, `byte_size/1`, `bit_size/1`, and
  constant-index `element/2` when `KnownRegType` proves container tags/bounds,
  block-hoisted `FlatMap` (`MapKeyIC`) shape guards across `BGetMapElements`,
  `BHasMapFields`, `MapGetAtomIc`, and `MapSize1` (checking `hdr` and literal
  `key_tuple` once per basic block so subsequent field projections compile to
  single `[obj_ptr + 16 + idx * 8]` loads, disambiguated across overlapping
  map literals by `CodeModule::type_table` `StructShapeHint`s via non-forcing
  `LazyTypeTable::eager_struct_shapes()` so non-loop `.erl` functions never
  decompress `Dbgi` ASTs), open-world
  entry-guarded Tier-2 parameter specialization (`Tier2EntryTypePlan` over
  Erlang `-spec`, Elixir `@spec`/`%Struct{}`, Gleam `.cache`, and ancillary
  `"DrmT"` metadata, branching cleanly to the generic Tier-1 entry block if any
  dynamic caller violates a declared signature), Tier-2 self-tail-recursive loop
  specialization (`Option B` type- and range-guarded pre-headers keeping finite
  `f64` accumulators unboxed in hardware FP registers across loop backedges with
  zero per-iteration `HDR_FLOAT` heap allocations, fusing `erlang:float/1 +
  BFload` into `fcvt_from_sint`, folding `BFload` float literals to `f64const`,
  eliding redundant overflow checks on range-proven and countdown `i61` loop
  counters even without explicit `when` guards, and boxing lazily only on loop
  exit, reduction yield, or cold callouts), intra-block
  verified heap slack (`block_verified_slack` from `BTestHeap`/`BAllocate`),
  scoped `BReturn` dispatch, inline `i61` overflow arithmetic (`BAdd`/`BSub`/
  `BMul`/`BDiv`/`BRem` plus `BBsl`/`BBsr` for shifts `0..58`), inline canonical
  external list and hash BIFs (`erlang:'++'/2` for `[] ++ Rhs`, `[H] ++ []`, and
  2-word `Young` bump `[H] ++ Rhs` in both body and tail position, `lists:reverse/2`
  for 0- and 1-cell fast cases backed by slice-level `rt_fast_ext_bif`, and
  register-returned scalar `erlang:phash2/1,2` via `rt_phash2_fast` with zero
  `BifCtx` setup), inline root-node CHAMP (`HDR_HAMT_NODE`, `>= 33` keys) 1-key
  `BGetMapElements` lookups for compile-time constant immediate keys alongside
  multi-key (`1..=8`) `BGetMapElements` and `BHasMapFields`, single-key `BPutMapExact`
  (`rt_put_map_exact_1`), selective-receive fast paths (`BRecvMarker`,
  `BLoopRec`, inline `BLoopRecEnd`, and `BRemoveMessage` when `seq_trace` is
  inactive), inline and multi-segment fused `BsMatch` (`BsStartMatch4` over
  `HDR_HEAP_BIN`/`HDR_REFC_BIN`/`HDR_SUB_BIN` with single-owner in-place
  `HDR_MATCH_CTX` reuse and basic-block `FusedBsRun` window loads), closures
  (`BMakeFun3`, `BCallFun`), position-independent compound `SPACE_LITERAL` loads
  via `ctx.root_lits_ptr`, `Catch`/`Try` exception landing paths, intra-module
  `BCallOnly` tail loops, and `DenseInt` `br_table` plus `SortedWord` /
  `BSelectTupleArity` binary-search jump trees. Inline `BDiv`/`BRem` guard both
  `rhs == 0` (`badarith`) and `SMALL_MIN / -1` (`BigInt` promotion) in software
  before `sdiv`/`srem` on all architectures, and non-power-of-two `BsMatch`
  tail-unit checks use constant `urem_imm` lowering. Reductions use unsigned
  `u32` comparisons (`1..=u32::MAX`) at calls and loop backedges, never at
  `BReturn`; when `preemption_enabled` is `false` (`SlicePreemptionPolicy::Cooperative`),
  `JitCompiler`, `JitEngine`, `SharedJitEngine`, `AotRuntimeEngine`, and
  `AotCompileOptions` elide all backedge and call reduction-yield checks and
  float-materialization yield slow paths at compile time while preserving
  explicit yields (`receive` wait, `erlang:yield/0`, traps, and exit), and
  `SharedJitEngine::custom_beam_factory_with_handle` reads `SliceBudgetHandle`
  per turn (`Relaxed`) for live Preemptive budget tuning. When a `CodeModule`
  carries `ModuleCoverage` (`BCoverageFunc` or `BExecutableLine`), `compiler`
  lowers boolean stores and atomic `Add` increments inline across Tier-1,
  `CallConv::Tail` `fast_F_k`, and Tier-2 self-loops while retaining
  `Arc<ModuleCoverage>` on `CompiledModule` and skipping coverage-blind static
  `.text` AOT binding; modules loaded under `CoverageMode::None` emit zero extra
  instructions.
- **Native `MatchSpec` leaf JIT (`match_spec_jit`).** `MatchSpecJitCompiler`
  (`#![forbid(unsafe_code)]`) lowers `dreamvm-core-heap` `MsIrSpec` programs
  (multi-clause tuple/list heads, repeated `$1..$N` bindings, relational and
  IEEE `+0.0`/`-0.0` exact vs lossless `i61 -> f64` arithmetic guards, type
  predicates, boolean short-circuiting, `{element, K, Tuple}`, and `'$_'`/`'$$'`/
  `$N`/`true`/flat-tuple projections) into pure bounds-checked leaf machine code
  with zero relocations, zero traps, and zero stackmaps, sealed via
  `SealedNativeArtifact::seal_wx_with_sig` (`SAFE_SIG_MATCH_SPEC`) and returning
  `MS_JIT_FALLBACK_INTERP` (`u64::MAX`) on complex compound comparisons or
  non-flat body constructors so `dreamvm-core-heap`'s interpreter finishes with
  exact OTP parity.
- **Standard `perf-<pid>.map` and Linux `jitdump` profiling (`perf_jit`).**
  `PerfJitProfiler` (`#![forbid(unsafe_code)]`, activated on demand via
  `DREAMVM_PERF_MAP` / `DREAMVM_JITDUMP` or `JitEngine::with_perf_profiler` with
  zero overhead when disabled) emits standard `<hex_addr> <hex_size>
  beam:<mod>:<fun>/<arity>` map entries and Linux `perf inject` `jitdump` v1
  streams (`0x4A695444` `"JiTD"` header, `JIT_CODE_DEBUG_INFO` mapping native
  machine-code offsets back to `.beam` `"Line"`-chunk source files and 1-based
  line numbers via Cranelift `SourceLoc`, `JIT_CODE_LOAD` carrying raw native
  code bytes, and `JIT_CODE_CLOSE`).
- **Open-world and closed-world `.text` AOT object compiler and runtime (`aot`, `runtime`).**
  `compile_module_aot_object`, `compile_module_aot_object_with_world`, and
  `compile_closed_world_aot_modules` (`#![forbid(unsafe_code)]`) validate
  immediate atom coverage against a deterministic `FrozenAtomBase` and lower
  `CodeModule`s via `cranelift-object` for the host ISA or any explicit
  `target_lexicon::Triple` (`aarch64-apple-ios`, `x86_64-apple-darwin`,
  `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-gnu`) into relocatable PIC
  `.o` bytes (`AotCompiledObject` + `AotModuleMeta`) containing 16-byte-aligned
  exported `entry_symbol` and colocated `CallConv::Tail` `func_fast_symbols`
  with zero stackmaps, zero unexpected traps, and zero baked runtime
  `LiteralPool` or `fun_entry_id` constants. In closed-world mode
  (`ClosedWorldAotContext`), unique cross-module `CallConv::Tail` callees are
  declared as `Linkage::Import` symbols invoked via direct PC-relative
  `call rel32` / `bl` instructions, and
  pure allocation-free leaf callees of up to 8 instructions are inlined directly
  into caller SSA while guarding `ExportIC` epoch and `.text` address identity so
  hot-code replacement falls back cleanly to open-world dispatch and preserves
  exact OTP stacktraces on guard failure.
  `bind_static_aot_module`, `AotRuntimeEngine::register_static_aot`,
  `JitEngine::register_static_aot`, and
  `SharedJitEngine::with_static_aot_artifacts` (`StaticAotArtifactMap`,
  `try_bind_static_aot`) verify `beam_sha256` and publish linked
  `.text` addresses via `StaticNativeArtifact` with zero `mmap` syscalls.
- **Zero-Stackmap Pre-Callout Sync (`helpers`).** Before invoking any
  `extern "C"` helper in `JitHelperTable` (`BifHelperTable`, `JIT_HELPERS`),
  generated code flushes pinned `ActorHot` fields so `collect_minor_all`
  inspects only safe Rust slices without Cranelift stackmaps or pointer-walking
  ABI frames. `refresh_raw_views` grows `call_frames` (`CALL_FRAME_SLACK = 128`)
  and `catch_frames` slack only when needed, `rt_call_ext`, `rt_fast_ext_bif`,
  and `rt_call_bif_site` run cacheable `CoreBifRegistry` and list BIF calls
  directly without `with_synced_env` and refresh `space_ptrs` only if heap
  backing pointers moved, 16-byte-aligned `ExportIC::target_rx_ptr` entries
  carry 2-bit ABI tags (`EXPORT_IC_RX_FAST_TAG` for `CallConv::Tail` fast
  entries and `EXPORT_IC_RX_SYSV_TAG` for `SystemV` `entry_fn`), and helpers
  signal guard failure, intra-module jumps, or turn exit using `ERR_SENTINEL_TAG`
  (`0x7D`) values in `rax`.
- **Audited W^X and linked-`.text` native loader (`safe_aot_entry`, `safe_loader`, [ADR 0053](../decisions/0053-execution-word-integer-native-product.md)).**
  `StaticNativeArtifact::from_linked_text` (under 80 lines in
  `safe_aot_entry.rs`) and `SealedNativeArtifact::seal_wx` (under 250 lines
  combined across `safe_aot_entry.rs` and `safe_loader.rs`) enforce the native
  execution seam: `seal_wx` rejects empty buffers, artifacts exceeding
  `MAX_ARTIFACT_BYTES` (`16 MiB`), any external relocations, any hardware traps,
  and any stackmaps, copies bytes into anonymous `MmapMut`, transitions to
  `PROT_READ | PROT_EXEC` (`make_exec`) before any call, and bounds-checks
  `entry_offset` on `enter_jit_module`; `StaticNativeArtifact` validates
  non-null, 4-byte-aligned static `.text` function pointers for
  `enter_static_module`. Before calling `seal_wx` (and in `aot`), the compiler
  filters out Cranelift's static x64 `idiv` trap metadata
  (`INTEGER_DIVISION_BY_ZERO` and `INTEGER_OVERFLOW`), which are unreachable
  because inline `BDiv`/`BRem` guard `rhs != 0` and operate on sign-extended
  `i61` operands; all other trap codes remain fail-closed rejected.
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
  backward jumps. A single function over `JIT_UNIT_INSN_LIMIT` (`8,192` loaded
  instructions) stays interpreted (`admits_function` returns `false` and
  `compile_function` returns `JitCompileError::NotAdmitted`). A module loaded
  with line-breakpoint instrumentation (`+D`, see `dreamvm-core-code`) is never
  tiered up: its `debug_line` sites make the `erts_internal:breakpoint/4` call
  in the interpreter, so it stays interpreted. Likewise, no process runs JIT
  code while a breakpoint that acts on every process's calls exists (`meta`,
  `call_count`, or an `erts_debug:breakpoint/2` mark): the interpreter's call
  seams hit those breakpoints. `SharedJitEngine` spawns zero OS threads at
  construction and lazily spawns its dedicated `dream-jit-fast` (`<= 512`-
  instruction fast-lane) thread and up to four parallel `dream-jit` worker
  threads on demand when hot units claim tier-up, reusing thread-local Cranelift
  `FunctionBuilderContext` and codegen `Context` state and never blocking a
  scheduler thread, keeping turns interpreting until the native entry pointer is
  published into `module_rx_entry_ptr` or
  `func_jit_slots[func_idx].rx_entry_ptr`.

## Out of scope

### Out of domain

- **`.beam` parsing, bytecode lowering, and `CodeServer` module registration.**
  Owned by `dreamvm-core-code` (Layer 6).
- **Cross-scheduler process management, mailboxes, and drivers.** Owned by
  `dreamvm-core-actor` (Layer 7) and `dreamvm-core-exec` (Layer 8).
- **Build-time `.o` orchestration, whole-program tree-shaking, and CLI binary linking.**
  Owned by [`dreamvm-build`](dreamvm-build.md) and [`dreamvm-cli`](dreamvm-cli.md)
  (Layer 9), which drive `compile_module_aot_object` and
  `compile_closed_world_aot_modules` during `dreamvm build`.

## Runtime stance

`#![deny(unsafe_code)]`. `compiler.rs`, `helpers.rs`, `match_spec_jit.rs`,
`runtime.rs`, `perf_jit.rs`, and `aot.rs` carry `#![forbid(unsafe_code)]`;
`unsafe` is confined exclusively to `safe_aot_entry.rs` (under 80 lines) and
`safe_loader.rs` (under 250 lines combined) for `memmap2` RX sealing,
ABI-signature tagging (`SAFE_SIG_BEAM_MODULE` vs `SAFE_SIG_MATCH_SPEC`), static
`.text` pointer validation, and the bounds-checked `extern "C"` function-pointer
call seam. Generated code runs synchronously on the scheduler thread; runtime
JIT compiling happens on the engine's `dream-jit` threads.

## Verification

- `tests/feature_split_and_aot_runtime.rs`: verifies `aot-runtime` linked-`.text`
  execution via `StaticNativeArtifact` + `AotRuntimeEngine` and asserts via
  `cargo tree` that `aot-runtime` pulls zero `cranelift-*` or `memmap2`
  dependencies (`jit` pulls zero `cranelift-object`; `aot-emit` pulls zero
  `memmap2` or `cranelift-native`).
- `tests/aot_emit_cross_isa.rs`: verifies offline `compile_module_aot_object`
  across `aarch64-apple-ios`, `x86_64-apple-darwin`,
  `x86_64-unknown-linux-musl`, and `aarch64-unknown-linux-gnu` Mach-O and ELF
  objects with 16-byte-aligned symbols and zero undefined imports.
- `tests/tier2_loops_map_ic_and_perf_jit.rs`: verifies zero-alloc Tier-2 unboxed
  `f64` and `i61` loops, block-hoisted `FlatMap` (`MapKeyIC`) projections,
  `@safe_to_elide` container BIFs, and `perf-<pid>.map` + `jitdump` debug-line
  emission against `dreamvm-core-exec` and `erl`.
- `tests/tier2_four_language_types.rs`: verifies 3-way parity (`JitEngine` vs
  `dreamvm-core-exec` vs `erl`) across Erlang `-spec`, Elixir `@spec` +
  `defstruct` `%Struct{}` shape disambiguation, Gleam `.cache` + `.beam`, and
  `"DrmT"` chunks, adversarial lying-spec Tier-1 fallback safety (including
  `SMALL_MIN - 1` `BigInt` promotion), and self-hosted OTP `compile:noenv_forms/2`
  execution under `SharedJitEngine`.
- `tests/safe_loader_wx_and_faults.rs`: verifies fail-closed rejection of
  empty, oversized, relocating, trapping, or stackmap-bearing code buffers and
  out-of-bounds entry offsets, plus W^X RX sealing.
- `tests/aot_object_and_hot_reload.rs`: verifies `compile_module_aot_object`
  `.o` symbol/section/alignment layout, linked `.text` `StaticNativeArtifact`
  execution across shifted `LiteralPool`/`fun_entry_id` offsets, cross-module
  `FastFunc` GC pointer restoration, and open-world hot reload against `erl`.
- `tests/three_way_erlfuzz_diff.rs`: runs deterministic 3-way differential
  fuzzing and AST delta-minimization across `dreamvm-core-jit`,
  `dreamvm-core-exec`, and `erl`.
- `tests/i61_interval_boundary_proofs.rs`,
  `tests/jit_beam_differential_parity.rs`,
  `tests/jit_wave3b_bsmatch_export_ic_tierup.rs`, and
  `tests/s2b_coop_aarch64_and_match_spec_jit.rs`: verify `SMALL_MIN..=SMALL_MAX`
  `BigInt` promotion, real OTP 29 `.beam` fixture parity across `JitEngine`,
  `dreamvm-core-exec`, and `erl`, `SlicePreemptionPolicy::Cooperative` and
  dynamic `SliceBudgetHandle` tuning, `aarch64` (`AppleAarch64` and `SystemV`)
  codegen/relocation/division-guard parity, and 3-way `MatchSpec` JIT vs
  interpreter vs OTP 29 differential parity.
- `tests/native_coverage_jit.rs` and `tests/s5c_fun_eq_and_proc_info_diff.rs`:
  verify zero-overhead `CoverageMode::None` codegen, Tier-2 native line and
  function coverage counters, `binary_to_term(term_to_binary(F)) =:= F` and
  `FlatMap`/`HAMT` closure-key parity across interpreter and Tier-2 JIT, and
  cross-scheduler `process_info` (`parent`, `monitors`, `monitored_by`,
  `message_queue_data`, `last_calls`) and `process_flag(save_calls)` against
  pinned OTP.
