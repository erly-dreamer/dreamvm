# `dreamvm`

Layer: 9

## Purpose

`dreamvm` is the sole low-level embeddable BEAM virtual machine facade (`CoreVm`,
aliased as `Vm`). It composes the `dreamvm-core-*` runtime stack (`dreamvm-core-word`,
`dreamvm-core-heap`, `dreamvm-core-bif`, `dreamvm-core-code`, `dreamvm-core-actor`,
`dreamvm-core-exec`, and optional `dreamvm-core-jit`) with composable Cargo
features (`native-processes`, `beam-core`, `aot`, `jit`, subsystem flags, and the
`beam-std`, `mobile-aot`, and `server` presets).

Application authors should normally use [`dreamvm-native`](dreamvm-native.md). That
SDK provides host-owned lifecycles, typed native services, messaging, and
process handles. `dreamvm::Vm` (`CoreVm`) is the direct runtime surface used by
[`dreamvm-runner`](dreamvm-runner.md), [`dreamvm-cli`](dreamvm-cli.md),
[`dreamvm-host-runtime`](dreamvm-host-runtime.md), and real `.beam` differential
tests.

## Public surface

`Vm` (`CoreVm`, configured via `VmConfig` / `CoreVmConfig`) owns an `AtomTable`,
`CodeServer`, `PidSlotDirectory`, `PersistentTermTable`, `CoreEtsRegistry`,
`CorePortHost`, optional `CoreJitService` (`x86_64` and `aarch64` W^X Cranelift
backend), `CodePath`, and multi-scheduler worker pool (`N >= 1` OS threads with
dedicated BEAM interpreter stacks).

- `Vm::new` and `Vm::with_config` construct a fresh isolated VM instance with
  bootstrap atoms, embedded BEAM support modules (`dreamvm_user_io` from
  [`dreamvm-core-exec`](dreamvm-core-exec.md), `dreamvm_boot`,
  `dreamvm_dist_ac`, and `dreamvm_net_kernel`), and all linked
  `CoreBifRegistration` entries retained. `CoreVmConfig::slice_policy`
  (`CoreSlicePolicy::Preemptive(NonZeroU32)` or `CoreSlicePolicy::Cooperative`),
  `Vm::slice_budget_handle`, `Vm::set_slice_reductions`, and
  `Vm::set_slice_policy` configure and live-update preemption slice budgets.
- `Vm::boot_through_init` boots OTP: it starts `erts_code_purger` and runs
  `erl_init:start(init, BootArgs)`, so OTP's `init:boot/1` runs the boot script,
  `-s`/`-run`/`-eval` and `.erlang`. `dreamvm_boot` is DREAM's boot-time
  extension, which the launcher passes as the first `-s`: `start/1` starts
  `dream.toml` applications, and `daemon/1`, for `dreamvm daemon`, also adds
  the `dream_ring_buffer` logger handler.
- `Vm::load_file` and `Vm::load_bytes` lower `.beam` modules into `CodeModule`
  records via [`dreamvm-core-code`](dreamvm-core-code.md) and publish them into
  the VM's `CodeServer`.
- `Vm::configure_code_path` installs search directories, `.ez` archives, and
  embedded runtime or application archives (`CodePath`) together with lazy
  on-demand `error_handler` and `code` hooks.
- `Vm::call_mfa`, `Vm::run_scheduled_etf`, and `Vm::run_scheduled_etf_with_kernel_io`
  admit BEAM processes on
  the actor scheduler and return typed `CoreExecOutcome` results (`Value`,
  `Exception`, or `Halted`) without terminating the embedding Rust process.
- `Vm::run_scheduled_etf_bounded` runs `Vm::run_scheduled_etf` under an
  `EntryBudget` of cumulative reductions and idle wait time, returning
  `BoundedRunError::ReductionLimit` or `BoundedRunError::IdleLimit` once the
  entry exceeds either limit.
- `Vm::park_daemon_until_halt_or_stop` drives long-lived daemon and distributed
  node execution across the configured scheduler worker threads until an explicit
  halt or stop signal arrives. `Vm::stop` performs a bounded scheduler drain, and
  `Vm::run` pairs construction with guaranteed shutdown on both `Ok` and early
  `Err` returns. `Vm::verify_beam_module_exports` checks all linked
  `#[beam_module]` `BeamModuleImportDeclaration` entries against loaded exports.
- `Vm::capture_snapshot_before_listen`, `Vm::from_snapshot`, and
  `Vm::from_snapshot_with_config` (`PrevalidatedBootImage`,
  `SnapshotCaptureError`, `SnapshotDecodeError`) capture quiescent VM state at
  the `before_listen` barrier into a SHA-256-verified binary or `64 B`-aligned
  Rust `.rodata` source module (`emit_rust_rodata_module` / `from_static_spec`)
  and instantiate fresh VMs sharing immutable `FrozenAtomBase`,
  `BytecodeStream`, `LiteralPool`, and `OldSpace::StaticBorrowed` actor heaps
  while advancing `alloc_ref_id()` and reseeding OS CSPRNG entropy.
- `Vm::new_sandboxed_isolate`, `Vm::isolate_from_snapshot`, `Vm::call_with_fuel`,
  `Vm::resume_with_fuel`, `Vm::run_with_fuel`, and `Vm::capture_crashdump`
  (`IsolateConfig`, `IsolateMemoryQuota`, `IsolateFuelBudget`,
  `VirtualIoRealm`, `SignedCodeVerifier`, `IsolateBridge`,
  `IsolateSchedulerPool`, and `AuditSink` / `CborVecAuditSink`) run untrusted or
  multi-tenant BEAM workloads with split atom deltas, private inline caches,
  per-isolate memory and reduction quotas, default-deny I/O capabilities,
  value-only cross-isolate bridges, and `process_flag(sensitive, true)`-redacted
  forensic crashdumps.
- `OS_MON_NATIVE_CHILD_TYPES` and `os_mon_native_child` provide the native
  `cpu_sup`, `memsup`, and `disksup` workers that `os_mon:init/1` names in its
  child specifications. `dreamvm:spawn_native/2,3` itself belongs to
  [`dreamvm-host-runtime`](dreamvm-host-runtime.md); `dreamvm-cli` attaches
  that host to its `Vm` with these workers.

## Execution architecture

All `.beam` modules are parsed and lowered through
`dreamvm_core_code::beam_loader::load_beam_module`, which materializes literal
pools directly into `SPACE_LITERAL` word buffers and emits a compact 1-word-per-PC
bytecode stream. Execution runs on `dreamvm-core-exec` over `dreamvm-core-actor`
process heaps (`dreamvm-core-heap`), with hot compact modules tiering up onto
`dreamvm-core-jit` native code at reduction preemption boundaries when JIT
compilation is enabled.

Re-loading a module stages and commits a new epoch in `dreamvm_core_code::CodeServer`
while preserving OTP two-generation (`current` and `old`) semantics and `on_load`
callbacks. First-party BIFs (`dreamvm-bif-*`, `dreamvm-core-bif`, `dreamvm-ets`,
and `dreamvm-logging`) are linked via explicit crate anchors (`retain_core_bif_registrations`)
and resolved through `inventory::iter::<CoreBifRegistration>` without global
mutable state across independent `Vm` instances.

## Error contract

`VmError` (`CoreVmError`) reports typed causes for I/O failures, `.beam` format
and lowering errors (`BeamLoadError`), missing modules or unexported functions,
boot-script errors, and runtime execution faults. Uncaught BEAM exceptions and
explicit `erlang:halt` requests return structured `CoreExecOutcome` variants so
callers such as `dreamvm-cli` map them to OTP-compatible exit codes.

## Dependencies

- [`dreamvm-core-word`](dreamvm-core-word.md), [`dreamvm-core-heap`](dreamvm-core-heap.md),
  [`dreamvm-core-bif`](dreamvm-core-bif.md), [`dreamvm-core-code`](dreamvm-core-code.md),
  [`dreamvm-core-actor`](dreamvm-core-actor.md), [`dreamvm-core-exec`](dreamvm-core-exec.md),
  and [`dreamvm-core-jit`](dreamvm-core-jit.md): the sole VM execution spine.
- First-party BIF, ETS, port, and logging providers: `dreamvm-bif-asn1`,
  `dreamvm-bif-crypto`, `dreamvm-bif-erlang`, `dreamvm-bif-file`,
  `dreamvm-bif-inet`, `dreamvm-bif-jiffy`, `dreamvm-bif-lists`,
  `dreamvm-bif-maps`, `dreamvm-bif-os-mon`, `dreamvm-bif-password`,
  `dreamvm-bif-zstd`, [`dreamvm-ets`](dreamvm-ets.md),
  [`dreamvm-port`](dreamvm-port.md), and [`dreamvm-logging`](dreamvm-logging.md).
- `erly-etf` and `erly-symbols` for external term boundaries and canonical
  identities.

## Verification

Tests compile and run real `.beam` modules and OTP stdlib codecs against the
pinned OTP release, including deep recursion stack-safety (`sieve_stack_overflow`),
higher-order BIFs, Unicode normalization, string operations, `diameter`,
`megaco`, and `snmp` ASN.1/BER codecs, and multi-scheduler JIT tier-up.

```console
cargo nextest run -p dreamvm
SIEVE_OVERFLOW_N=30000 cargo test --release -p dreamvm --test sieve_stack_overflow
just gate
```

See [Architecture](../design/architecture.md) for the crate layer map and
[Test discipline](../stewardship/test-discipline.md) for real-`.beam` and
differential oracle requirements.
