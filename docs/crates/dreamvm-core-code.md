# `dreamvm-core-code`

Layer: 6 (depends on `dreamvm-core-word`, `dreamvm-core-heap`, `dreamvm-core-bif`, and `erly-{symbols,etf,beam-format,beam-disasm}`).

## Purpose

`dreamvm-core-code` parses compiled OTP 29 `.beam` modules, materializes
module literals directly into `SPACE_LITERAL` word arenas, lowers BEAM opcodes
into a dense 64-bit `BytecodeStream`, and manages active and `on_load`-staged
modules inside `CodeServer`.

## Scope

- **OTP 29 `.beam` loader (`beam_loader`).** `load_beam_module` parses `.beam`
  chunks via `erly-beam-format` and `erly-beam-disasm`, lowers instructions
  into 1-word-per-PC `Insn(u64)` sequences, resolves labels and export tables,
  and materializes `LitT` and inline compound literals (`Tuple`, lists,
  `HeapBin`/`RefcBin`/bitstrings, `Float`, `FlatMap` + canonical `KeyTuple`,
  `HAMT` for `> 32` keys, and external fun descriptors) directly into
  `SPACE_LITERAL` with zero per-turn deserialization.
- **Compact instruction and operand descriptors (`lib.rs`).** Defines `Insn(u64)`,
  `Opcode`, `Reg16` (`X`/`Y` register tags), `Op16` (`XReg`, `YReg`,
  `SmallImm14`, `LiteralIdx14`), `JumpTableDesc` (`DenseInt` O(1) dispatch and
  `SortedWord` binary search), `FunctionDesc`, `BifSiteDesc`, `LambdaDesc`,
  `MakeFunDesc`, `TupleBuildDesc`, `UpdateRecordDesc`, and inline-cache
  descriptors (`ExportIC`, `MapKeyIC`, `BifIC`).
- **Module registry and transactional `on_load` (`CodeServer`).** Indexes
  modules by `u32` `mod_id` (`O(1)` lookup without `Arc` cloning on `ExportIC`
  hits), tracks global code `epoch`, relocates per-module literal pools into
  `CodeServer::global_literals`, and runs `load_with_on_load` with a
  `std::mem::DropGuard` that rolls back `staged_on_load` and literal-pool
  growth if an `on_load` hook fails or unwinds.
- **Category attribution.** Module instruction slices and metadata tables are
  allocated via `OriginAlloc<Code>`.

## Out of scope

### Out of domain

- **Interpreter dispatch, scheduler run queues, and actor state.** Owned by
  `dreamvm-core-actor` (Layer 7) and `dreamvm-core-exec` (Layer 8).
- **Cranelift native code compilation and W^X memory sealing.** Owned by
  `dreamvm-core-jit` (Layer 8).

### Deferred (with engineering reason)

- **Two-generation `(current, old)` module retention and lingering-process
  `check_process_code` / `purge_module` reclamation.** `CodeServer` currently
  keeps loaded `CodeModule` entries by `mod_id` in `modules_by_id` and updates
  the `active` map on reload; adding explicit old-generation tracking and
  process-frame scanning requires integration with the scheduler-wide actor
  table in `dreamvm-core-exec`.

## Runtime stance

`#![forbid(unsafe_code)]`. Synchronous, sans-I/O `.beam` parsing, lowering, and
in-memory code registration.

## Verification

- Unit tests in `src/lib.rs` verify `JumpTableDesc` layouts and `CodeServer`
  `DropGuard` rollback on aborted `on_load`.
- `tests/bucket_c_otp29_fixtures_load.rs`: loads real OTP 29 `.beam` fixtures
  through `load_beam_module` and verifies exports, literals, and lowered code.
- `tests/adversarial_beam_resilience.rs`: verifies typed error rejection
  (`BeamLoadError`) on truncated, malformed, and out-of-range `.beam` inputs.
- `tests/code_origin_accounting.rs`: verifies `OriginAlloc<Code>` live-byte
  accounting and zero-leak cleanup on drop.
