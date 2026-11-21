# `dreamvm-core-jit`

Layer: 8 (same-layer peer depending on `dreamvm-core-word`, `dreamvm-core-heap`, `dreamvm-core-code`, `dreamvm-core-actor`, and `dreamvm-core-exec`).

## Purpose

`dreamvm-core-jit` compiles `dreamvm-core-code`'s 64-bit `BytecodeStream` into
native host machine code using Cranelift, seals generated buffers behind a
strict W^X boundary (`safe_loader`), and executes compiled modules through
`JitEngine` with exact BEAM semantic parity against `dreamvm-core-exec`.

## Scope

- **Register-pinned Cranelift compiler (`compiler`).** `JitCompiler` lowers
  `CodeModule::insns` into System V AMD64 `extern "C"` machine code (`fn(*mut
  ActorHot, *mut JitTurnCtx) -> RawOutcomePair` in `(rax, rdx)`), pinning
  `young_top`, `reds`, `X[0..5]`, and XMM `FR[0..15]` in SSA registers
  (`X6..` are addressed directly in the scheduler's `XRegFile`, whose live
  window a native cross-module call widens to the callee's registers), using
  branchless `space_ptrs[(w & 0x18)]` direct loads across `Young`, `Old`, and
  `Literal`, inline `i61` overflow arithmetic, inline `Young` bump allocation
  for `Cons`/`Tuple`/`Float`, inline `MapKeyIC` field loads, inline `BsMatch`
  (`BsStartMatch4`, `BsGetInteger2` with native `bswap`, `BsGetBinary2`),
  closures (`BMakeFun3`, `BCallFun`), `Catch`/`Try` exception landing paths,
  intra-module `BCallOnly` tail loops, and `DenseInt` `br_table` plus
  `SortedWord` / `BSelectTupleArity` binary-search jump trees.
- **Zero-Stackmap Pre-Callout Sync (`helpers`).** Before invoking any
  `extern "C"` helper in `JitHelperTable` (`JIT_HELPERS`), generated code
  flushes pinned `ActorHot` fields so `collect_minor_all` inspects only safe
  Rust slices without Cranelift stackmaps or pointer-walking ABI frames.
  Helpers signal guard failure, intra-module jumps, or turn exit using
  `ERR_SENTINEL_TAG` (`0x7D`) values in `rax`.
- **Audited W^X native loader (`safe_loader`, [ADR 0053](../decisions/0053-execution-word-integer-native-product.md)).**
  `SealedNativeArtifact::seal_wx` (under 250 lines in `safe_loader.rs`) rejects
  empty buffers, artifacts exceeding `MAX_ARTIFACT_BYTES` (`4 MiB`), any
  external relocations, any hardware traps, and any stackmaps, copies bytes into
  anonymous `MmapMut`, transitions to `PROT_READ | PROT_EXEC` (`make_exec`)
  before any call, and bounds-checks `entry_offset` on `enter_jit_module`.
- **Cross-module `ExportIC` native calls and lock-free `FuncJitSlot` warmup tiering (`JitEngine`).**
  Compiles and caches `SealedNativeArtifact` instances per `mod_id`, dispatches
  cross-module `24`-byte `ExportIC` native calls with `ModuleEpoch` hot-reload
  invalidation, and promotes hot functions from interpreter execution via
  lock-free `AtomicU8` `FuncJitSlot` call-count warmup thresholds.
  A module loaded with line-breakpoint instrumentation (`+D`, see
  `dreamvm-core-code`) is never tiered up: its `debug_line` sites make the
  `erts_internal:breakpoint/4` call in the interpreter, so it stays
  interpreted. Modules loaded without `+D` carry no sites and tier up as usual.
  Likewise, no process runs JIT code while a breakpoint that acts on every
  process's calls exists (`meta`, `call_count`, or an `erts_debug:breakpoint/2`
  mark): the interpreter's call seams hit those breakpoints.
  `SharedJitEngine` compiles a module that wins its tier-up claim on its own
  `dream-jit` thread, never on a scheduler thread: a compile can last far
  longer than a time slice, and every process on that scheduler, its timers
  included, would wait for it (a `receive ... after 500` once waited five
  seconds). Turns keep interpreting the module until its native entry is
  published; `compiled_module_count` waits for queued compiles to finish.
  A module over `JIT_MODULE_INSN_LIMIT` (12,000 loaded instructions) is never
  compiled: a whole module lowers to one Cranelift function, whose compile
  cost climbs steeply past that size, and only compiler passes and generated
  parsers and tables such as `unicode_util` are larger. `admits` gates every
  compile, and `get_or_compile` refuses such a module with
  `JitCompileError::NotAdmitted`. `SharedJitEngine`'s tiered path is
  stricter: `CodeModule::try_claim_cluster_tierup` in `dreamvm-core-code`
  claims only a module of at most 2,048 instructions, and above 192 only
  after four module entries per instruction, so larger modules such as
  `lists` and `erl_eval` stay interpreted in a running VM. The curve is in
  `docs/perf/inside-out-optimization-map.md`.

## Out of scope

### Out of domain

- **`.beam` parsing, bytecode lowering, and `CodeServer` module registration.**
  Owned by `dreamvm-core-code` (Layer 6).
- **Cross-scheduler process management, mailboxes, and drivers.** Owned by
  `dreamvm-core-actor` (Layer 7) and `dreamvm-core-exec` (Layer 8).

### Deferred (with engineering reason)

- **Ahead-of-time (`--eject`) native object emission.** `JitCompiler` currently
  targets in-memory `SealedNativeArtifact` execution; emitting linkable static
  object archives awaits re-hosting `dreamvm-build` onto `dreamvm-core-code`.

## Runtime stance

`#![deny(unsafe_code)]`. `compiler.rs` and `helpers.rs` carry
`#![forbid(unsafe_code)]`; `unsafe` is confined exclusively to `safe_loader.rs`
for `memmap2` RX sealing and the bounds-checked `extern "C"` function-pointer
cast. Generated code runs synchronously on the scheduler thread; compiling
happens on the engine's `dream-jit` thread.

## Verification

- `tests/safe_loader_wx_and_faults.rs`: verifies fail-closed rejection of
  empty, oversized, relocating, trapping, or stackmap-bearing code buffers and
  out-of-bounds entry offsets, plus W^X RX sealing.
- `tests/i61_interval_boundary_proofs.rs`: verifies exact `SMALL_MIN..=SMALL_MAX`
  boundary arithmetic and `BigInt` promotion parity across JIT and interpreter.
- `tests/jit_beam_differential_parity.rs`: runs real OTP 29 `.beam` fixtures
  through both `JitEngine` and `dreamvm-core-exec`, asserting identical
  results, exceptions, and `erl` parity.
