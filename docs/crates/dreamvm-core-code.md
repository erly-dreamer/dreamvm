# `dreamvm-core-code`

Layer: 6 (depends on `dreamvm-core-word`, `dreamvm-core-heap`, `dreamvm-core-bif`, `erly-symbols`, and `erly-etf`; with the default `loader` feature enabled, also depends on `dreamvm-resources`, `erly-inspect`, `erly-beam`, `erly-release`, `erly-syntax`, and `erly-types`).

## Feature gate (`loader`)

`default = ["loader"]` enables `.beam` chunk loading (`beam_loader`, `debug_info`, `cpu_topology`), bundle/archive/boot-script loaders (`bundle`), and lazy type-table distillation (`type_table`'s `loader_distill`). With `--no-default-features`, AOT/snapshot consumers still keep `CodeServer`, `CodeModule`, `BytecodeStream`, `Insn`, `snapshot_codec`, `nif_interception`, and pinned toolchain constants (`SUPPORTED_OTP_RELEASE`, `MISE_PIN_REBAR`, `MISE_PIN_GLEAM`, sourced from `mise.toml` in `build.rs` so `dreamvm-embedded-bundles` re-exports them without upward dependency leaks) without pulling `.beam` parser, `flate2`, or `zip` dependencies.

## Purpose

`dreamvm-core-code` parses compiled OTP 29 `.beam` modules, materializes
module literals directly into `SPACE_LITERAL` word arenas, lowers BEAM opcodes
into a dense 64-bit `BytecodeStream`, and manages 2-generation `(curr, old)`
and `pending` `on_load` module lifecycles inside `CodeServer`.

## Scope

- **OTP 29 `.beam` loader (`beam_loader`, `debug_info`, `cpu_topology`).**
  `load_beam_module` parses `.beam` chunks (including 64 MiB-bounded gzipped
  `.beam` containers, `"DbgB"` debug chunks, and `"Recs"` native-record chunks)
  via `erly-beam` (`disasm`), deduplicates `FunT` lambda
  rows in `O(N)` (`erts_put_fun_entry2`), lowers instructions into 1-word-per-PC
  `Insn(u64)` sequences, resolves labels and export tables,
  and materializes `LitT` and inline compound literals (`Tuple`, lists,
  `HeapBin`/`RefcBin`/bitstrings, `BigInt`, `Float`, `FlatMap` + canonical
  keys tuple, `HAMT` for `> 32` keys, native records, and external fun
  descriptors) directly into `SPACE_LITERAL` with zero per-turn deserialization.
  `cpu_topology` delegates pure host CPU-topology detection, `cput_e2i` grammar
  validation, and `cput_i2e` shaping to `erly_inspect::system_info`, wrapping only the
  `TurnRead` entry points for `erlang:system_flag/2`.
  `beamfile_module_md5` validates executable framing and `Recs`/`DbgB` chunks
  for `erts_internal:beamfile_module_md5/1`. Like OTP's loader it admits X
  registers below `MAX_X_REGS` (`1024`, OTP `MAX_REG`) and arities up to
  `MAX_ARG` (`255`), and it records each module's `x_regs_needed`: the
  registers its code and arities can touch, which bounds the live register
  window of a process running it. It rejects what OTP's loader rejects, with a
  typed `BeamLoadError` and never a panic: allocation lists outside
  `marshal_allocation_list`'s bounds, a label defined twice or at or above the
  `Code` header's count, odd-length pair lists, and a record created without
  its local definition. A `test_heap` need keeps its full 32 bits; an
  `allocate_heap` need above 16 bits lowers to the frame and a separate heap
  test. A value OTP accepts that a 16-bit instruction field cannot hold, such
  as a stack frame above 65535 words, is `ImplementationLimit` rather than a
  truncated value.
- **Runtime bundles, code search paths, and OTP boot scripts (`bundle`).**
  Owns `CodePath`, `CodePathSources`, `RuntimeBundle`, `RuntimeProfile`,
  `ApplicationBundle`, `EmbeddedApplication`, `EmbeddedArchive`, `.ez` archive
  caching (`ez_archive`), OTP `.boot` script parsing (`BootScript`,
  `parse_boot_script`), `.app`/`sys.config`/`vm.args` parsing (`artifacts`),
  `application_controller:start/1` descriptor packing (`app_descriptor`), and
  the boot `-bindir` (`erts_bindir::otp_bindir`: an installed root's
  `erts-<vsn>/bin`, or the embedded OTP archive's `inet_gethost` written once
  to a per-user cache directory),
  plus link-time NIF package interception metadata (`nif_interception`,
  `register_nif_interception!`). The atoms a static NIF library creates as it
  loads are already in core-word's boot atom table at OTP's indices, so an
  intercepted `load_nif` creates none.
- **Compact instruction and inline-cache descriptors (`lib.rs`).** Defines
  `Insn(u64)`, `Opcode`, `Reg16` (`X`/`Y` register tags), `Op16` (`XReg`,
  `YReg`, `SmallImm14`, `LiteralIdx14`), `InsnTypeHints` and `RegTypeHint`
  (`CodeModule::insn_type_hints` lowered from OTP `.beam` `"Type"`-chunk
  `TypedReg` annotations, including `SmallI61`-bounded integer intervals and
  byte-aligned `Binary` units), `JumpTableDesc` (`DenseInt` O(1) dispatch and
  `SortedWord` binary search), `FunctionDesc`, `BifSiteDesc`, `InlineBifKind`
  (`CodeModule::bif_inline_kinds` for inline JIT guard/scalar BIF lowering),
  `ExtCallInlineKind` (`CodeModule::ext_call_inline_kinds` for canonical
  `erlang:'++'/2` and `lists:reverse/2` external call sites), `LambdaDesc`,
  `MakeFunDesc`, `TupleBuildDesc`, `UpdateRecordDesc`, 24-byte `ExportIC` and
  `MapKeyIC` descriptors, 16-byte `BifIC` descriptors, and lock-free
  `FuncJitSlot` tiering slots (`state: AtomicU8`, `hotness: AtomicU32`,
  `rx_entry_ptr: AtomicU64`) paired with `CodeModule::func_fast_rx_ptrs`
  (register-passed `CallConv::Tail` native function entries) and `JitTierClaim`
  (`WholeModule` up to `JIT_WHOLE_MODULE_INSN_LIMIT = 512` instructions, or
  per-function `Function(usize)` up to `JIT_FUNC_INSN_LIMIT = 8,192`
  instructions per function in modules of any size once `hotness` reaches
  `JIT_FUNC_WARMUP_HOTNESS = 256` with `JIT_FUNC_ENTRY_WEIGHT = 8` per function
  entry and `1` per loop backedge).
- **Two-generation `(curr, old, pending)` `CodeServer` with `on_load` isolation and purge.**
  Indexes modules by `u32` `mod_id` (`O(1)` lookup without `Arc` cloning on
  `ExportIC` hits), tracks global code `epoch`, isolates `pending` `on_load`
  candidates from external callers with `std::mem::DropGuard` rollback on
  failure or unwind, shifts replaced modules from `curr` to `old` on hot
  reload, and exposes `check_process_code` and lingering-process `purge_module`
  reclamation. Purging old code, or rolling back a failed `on_load` (OTP purges
  it as `prepare_on_load` old code), retires the module's literal block, so the
  literal-area collector releases it as `purge_module` queues the area with
  `erts_queue_release_literals`.
- **Shared literal pool.** Each module's literals are one block of the VM's
  `LiteralPool` (`CodeServerShared::literals`, reached as `literal_pool`), which it
  shares with the `persistent_term` table; the block may reuse a range freed by an
  earlier release. `CodeModule::literal_block` records it, and the literal area's
  OTP size (each `LitT` entry decoded flat, plus attributes and compile info) sizes
  the old heap a copying process reserves. Loading does not publish the block:
  each copy-on-write `CodeServer` version records the pool version that resolves its
  modules (`literal_version`), and `global_literals` publishes on first need, which
  a scheduler asks for before a turn runs code of that version. Cloning a version
  copies no literal words. `CodeServerShared::literal_area_collector`
  records the VM's collector process.
- **Staged loads decode once.** A queued image (`StagedImage`) is either `.beam`
  bytes or the module `erlang:prepare_loading/2` already decoded and lowered with
  the code server's `load_options`; `finish_loading/1` hands that module to the
  coordinator, which installs it without decoding it again, as OTP's prepared
  code does.
- **Export entries (`export_entry_active`).** `CodeServer` retains permanent
  export-entry identities (`active_export_stubs` behind `Arc<HashSet>` for `O(1)`
  version clones) admitted by module loads (exports, `ImpT` imports, and `LitT`
  external funs), `make_fun/3`, distribution, and trusted `binary_to_term`.
  `make_export_stub` stages entries in `staged_export_stubs` and commits them on
  the next module load, delete, or purge, matching OTP's staging export table.
- **Function breakpoints (`breakpoints`).** One record per trace session on
  each loaded function, as OTP's `GenericBp`: the `global` and `local` call
  traces with their match specifications, a `meta` trace with its tracer, and
  the `call_count`, `call_time` and `call_memory` profiles. When a function
  already carries another non-`global` breakpoint class, `pause` or `restart` on
  an absent profile class materializes it active (`set_function_break` in
  `beam_bp.c`); without an existing function breakpoint, `pause` and `restart`
  leave absent profiles uninstalled. The legacy session's record also carries
  `erts_debug:breakpoint/2`'s debug mark, which matching skips for BIFs and a
  global `trace_pattern` clears. `CodeServer` applies each `trace_pattern`
  change or debug mark to the matched functions and publishes whether any
  breakpoint exists and whether one acts on every process.
- **Fun entries.** ERTS shares one fun entry between loads of the same code,
  so a generation's funs carry the `mod_id` of the first generation of their
  module published with the same `uniq` (MD5), `CodeModule::fun_entry_id`.
  Funs of two loads of the same code are then the same term words: `=:=`,
  hashing, ETS keys and the external format need no table. The code server
  records each generation's module and each lambda's `index` and `old_uniq`
  in the VM's `FunIdentityTable` (`dreamvm-core-word`), which term order
  reads. A call runs the newest loaded generation with the entry's code
  (`CodeServer::fun_generation`), as ERTS re-binds an entry when the same code
  loads again; decoding a fun finds its entry by module and `uniq`, even after
  a purge.
- **Retained lambda tables of purged generations.** A purge or an aborted
  `on_load` drops a generation's code but keeps its module name, `uniq` (MD5)
  and lambda descriptors in `RetiredLambdas`, by `mod_id`, because a fun keeps
  naming its entry after the code is gone. `CodeServer::fun_code` answers
  from the loaded generation or this table, so `fun_info/1,2`, fun printing,
  the external term format and `is_function/2` still describe such a fun, and
  `call_fun` runs a loaded generation with the same `uniq` when there is one.
  The table only grows: one entry per
  purged generation that defines funs, a few words per lambda, held for the
  VM's lifetime. Pruning an entry once no fun names it needs cold-handle
  custody of fun references; the backlog tracks it.
- **Debugger support (`debugger`, `line_breakpoints`).** The
  `erl_debugger` flags of `erl_debugger.c` (`+D` support and `+Dibpl` line
  instrumentation) and the registered debugger live on the code server. A
  module loaded while both are on records each `debug_line` marker as a
  `BDebugLine` site followed by an `erts_internal:breakpoint/4` call and a
  `BDebugLineRestore`, as OTP's loader instruments `i_debug_line`; armed
  `(module, line)` breakpoints sit beside the function breakpoints and are
  forgotten with them when the module is reloaded or deleted.
- **Native runtime code coverage (`CoverageMode`, `ModuleCoverage`, `BExecutableLine`, `BCoverageFunc`).**
  `CodeServerShared` stores the active global `CoverageMode` (`none`, `function`,
  `function_counters`, `line`, or `line_counters`), included in `LoadOptions`
  so prelowered caches never bypass load-time instrumentation. Modules loaded
  under `CoverageMode::None` without `BEAMFILE_FORCE_LINE_COUNTERS` store
  `CodeModule::coverage = None` and emit zero coverage instructions. Under
  `function` or `function_counters`, `beam_loader` emits `BCoverageFunc` at each
  tracked function `entry_pc` (excluding compiler-synthesized `module_info/0,1`);
  under `line` or `line_counters` (or when `Line` chunk flag
  `BEAMFILE_FORCE_LINE_COUNTERS` is set), `beam_loader` deduplicates valid
  `executable_line` location indices in first-encounter order into
  `BExecutableLine` probes, derives per-function boolean coverage from executed
  line slots inside each function, and falls back to `CoverageMode::None` when a
  module lacks `BEAMFILE_EXECUTABLE_LINE` or valid `executable_line` entries.
- **Four-language `ModuleTypeTable`, hot-reload signature contracts, narrow `-callback` checks, and cold EEP-54 diagnostics (`type_table`, `eep54`).**
  `build_lazy_beam_type_table`, `distill_beam_type_table`, and
  `CodeModule::attach_gleam_cache[_with_deps]` populate `CodeModule::type_table`
  (`LazyTypeTable` dereferencing to `ModuleTypeTable`, allocated inside
  `OriginAlloc<Code>`, lazily distilling `"Dbgi"` on first query so cold boot
  touches zero `-spec`/`@spec` ASTs or BDDs, and serialized through
  `snapshot_codec`) from four static and gradual type channels plus the optional
  ancillary `"DrmT"` (`DreamType` v1) `.beam` chunk (`encode_drmt_v1`,
  `append_drmt_chunk`, skipped harmlessly if absent or malformed without altering
  `beamfile_module_md5`):
  1. OTP 29 `.beam` `"Type"` chunk (`beam_ssa_type` parameter/register bounds),
  2. Erlang `Dbgi` `abstract_code` (`erly-syntax::erl_ast` + `spec` +
     `erly-types::spec_lower` + `erly-types` `-spec`/`-type`/`-opaque` parameter/return
     summaries and `IntBounds`),
  3. Elixir `:elixir_v1` `Dbgi` (`erly-syntax::elixir_dbgi` + `elixir_spec` `@spec`
     and `defstruct` closed `FlatMap` `StructShapeHint` key tuples interned in
     `SPACE_LITERAL`), and
  4. Gleam `.cache` `ModuleInterface` (`erly-syntax::gleam_cache` custom ADT variant
     arities, `Int`/`Float` signatures, and cross-module `references`).
  Each typed export and `TypedImportContract` carries a canonical 64-bit SHA-256
  structural signature fingerprint with De Bruijn type-variable normalization.
  On hot reload (`stage_on_load` / `commit_on_load`), `CodeServer` verifies
  live reverse-import contracts (`strict_reload_types = false` logs structured
  `dreamvm::reload` warnings, records `reload_signature_warnings`, bumps
  `ModuleEpoch`, and clears caller `ExportIC` targets; `strict_reload_types =
  true` rejects incompatible reloads at staging with
  `CodeLoadError::IncompatibleSignature` before mutating `curr`), runs
  sub-50-microsecond `-behaviour` / `@behaviour` callback verification via
  `erly-syntax::behaviours` (`validate_module_behaviours`), and exposes cold-path
  EEP-54 expected-vs-actual argument mismatch diagnostics and `error_info`
  `FlatMap` materialization (`eep54::diagnose_call_type_mismatch`,
  `materialize_eep54_error_info_map`) with zero hot-path overhead.
- **Category attribution, snapshot codecs, and isolate cloning (`snapshot_codec`).**
  Module instruction streams use `CodeSlice<T>` (`Static(&'static [T])`,
  `Shared(Arc<[T]>)`, or `Owned(Box<[T], OriginAlloc<Code>>)`) so `.rodata` boot
  snapshots borrow instruction words directly without heap copies, while
  `CodeServer::export_boot_snapshot` and `CodeServer::from_boot_snapshot`
  serialize and rehydrate pre-lowered module metadata, `persistent_term`,
  `app_env`, and fun-identity tables. `CodeModule::clone_with_fresh_ics` clones
  a module sharing its immutable `BytecodeStream` and side-descriptors while
  allocating private `ExportIC`, `MapKeyIC`, `BifIC`, and `FuncJitSlot` tables
  per sandboxed isolate, and `CodeServer::set_code_load_policy` /
  `set_deny_dynamic_nifs` enforce frozen-boot or signature-verified dynamic
  module loading without boot-module shadowing.

## Out of scope

### Out of domain

- **Interpreter dispatch, scheduler run queues, and actor state.** Owned by
  `dreamvm-core-actor` (Layer 7) and `dreamvm-core-exec` (Layer 8).
- **Cranelift native code compilation and W^X memory sealing.** Owned by
  `dreamvm-core-jit` (Layer 8).
- **Cluster-wide multi-node 2PC code reload coordination.** Owned by
  `dreamvm-code-server-cluster` (Layer 9).

### Deferred (with engineering reason)


## Runtime stance

`#![forbid(unsafe_code)]`. Synchronous, sans-I/O `.beam` parsing, lowering, and
in-memory code registration.

## Verification

- Unit tests in `src/lib.rs` verify `JumpTableDesc` layouts and `CodeServer`
  `DropGuard` rollback on aborted `on_load`.
- Integration tests verify `load_beam_module`, malformed `.beam` rejection,
  `OriginAlloc<Code>` accounting, and 4-language + `"DrmT"` type-table
  distillation and `snapshot_codec` round-trips across OTP 29 fixtures.
