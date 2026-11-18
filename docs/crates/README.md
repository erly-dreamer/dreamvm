# Crate scope documents

Each page records one crate's ownership, layer, scope boundaries, test
strategy, and design evidence. This directory is maintainer-facing: it exists
so a reviewer can tell whether a change grew a crate's scope, and so the
reasons behind a boundary survive the person who drew it.

Developers learning a public Rust API should start with that crate's rustdoc
and the [guides](../guides/README.md) instead. A scope doc records what a crate
refuses and why, which is the reviewer's question, not the user's.

[ADR 0005](../decisions/0005-per-crate-scope-docs.md) makes these mandatory:
every crate needs one before it gains a non-test dependent.

## The index

Grouped by architectural layer, the same assignment `cargo xtask check-layers`
enforces. Layers run bottom-up: a crate may depend on lower layers and its
same-layer peers, never upward. See the
[architecture overview](../design/architecture.md) for the tiers, and note that
layers 0-3 are the `erly` foundation crates DREAM builds on rather than DREAM's
own.

### Layer 4

- [`dreamvm-alloc`](dreamvm-alloc.md): counts each VM's heap allocations by
  memory category for `erlang:memory`.
- [`dreamvm-core-word`](dreamvm-core-word.md) — canonical 64-bit tagged words,
  space tags, boxed headers, VM atom and node-identity tables, and the
  `erly-symbols` identity bridge.
- [`dreamvm-loader`](dreamvm-loader.md) — `dreamvm-loader` turns a BEAM file
  into the representation that `dreamvm-ir` lowers for execution.
- [`dreamvm-term`](dreamvm-term.md) — DREAM's in-VM representation of BEAM
  values.

### Layer 5

- [`dreamvm-atom-table`](dreamvm-atom-table.md) — the atom set admitted by one
  DREAM VM.
- [`dreamvm-bif-traits`](dreamvm-bif-traits.md) — Shared traits for
  process-aware BIFs, generated environment shims, and higher-order callbacks.
- [`dreamvm-core-bif`](dreamvm-core-bif.md) — zero-`dyn`, single-register
  `BifRet<'call>` ABI, `CORE_BIF_TABLE` / `EXT_STDLIB_BIF_TABLE`, and zero-copy
  Rustler `0.37.4` bridge.
- [`dreamvm-core-heap`](dreamvm-core-heap.md) — generational per-actor
  `RegionOwner` Cheney GC, `OriginAlloc`, `FlatMap`/`HAMT`, binaries and
  `BsCreateBin`, `BigInt`, OTP 29 term comparison, cold resources,
  `SPACE_DETACHED` ETS, and zero-AST `etf_wire`.
- [`dreamvm-error`](dreamvm-error.md) — the values shared by BEAM exception
  handling and native BIF dispatch.
- [`dreamvm-etf`](dreamvm-etf.md) — DREAM's boundary for the Erlang external
  term format (ETF).
- [`dreamvm-fiber`](dreamvm-fiber.md) — `dreamvm-fiber` runs blocking-style
  Rust process bodies on VM-owned coroutine stacks.
- [`dreamvm-messaging`](dreamvm-messaging.md) — the typed mailbox vocabulary
  shared by DREAM's native process homes.
- [`dreamvm-native-code`](dreamvm-native-code.md) — the backend-neutral
  contract between native-code producers, static build assembly, and runtime
  binding.
- [`dreamvm-nif`](dreamvm-nif.md) — DREAM's typed Rust/BEAM conversion layer.
- [`dreamvm-resources`](dreamvm-resources.md) — the sans-I/O home for native
  resource lifecycles and small pieces of VM-owned coordination state that
  several higher layers share.
- [`dreamvm-timer`](dreamvm-timer.md) — the deadline-ordered timer store used
  by DREAM's process runtime.
- [`dreamvm-trace`](dreamvm-trace.md) — the trace-event vocabulary shared by
  the interpreter, scheduler, and host diagnostics.

### Layer 6

- [`dreamvm-bif-asn1`](dreamvm-bif-asn1.md) — Provides the three BIF entry
  points that OTP's `asn1rt_nif.so` NIF normally supplies.
- [`dreamvm-bif-crypto`](dreamvm-bif-crypto.md) — the native leaves behind
  OTP's `crypto` and `public_key` modules.
- [`dreamvm-bif-erlang`](dreamvm-bif-erlang.md) — BEAM built-in functions for
  `erlang` and the closely related runtime modules that share its term,
  process, and resource machinery.
- [`dreamvm-bif-file`](dreamvm-bif-file.md) — DREAM's native `prim_file`
  boundary.
- [`dreamvm-bif-inet`](dreamvm-bif-inet.md) — DREAM's native host for Erlang's
  socket APIs.
- [`dreamvm-bif-jiffy`](dreamvm-bif-jiffy.md) — a Rust implementation of the
  public `jiffy:encode/{1,2}` and `jiffy:decode/{1,2}` interface.
- [`dreamvm-bif-lists`](dreamvm-bif-lists.md) — the native `lists:*` operations
  DREAM needs in addition to the ordinary Erlang code in `lists.beam`.
- [`dreamvm-bif-maps`](dreamvm-bif-maps.md) — the native `maps:*` operations
  and the `erts_internal:*` iterator primitives consumed by `maps.beam`.
- [`dreamvm-bif-os-mon`](dreamvm-bif-os-mon.md) — the native metric readers and
  OTP application bridge behind `os_mon`.
- [`dreamvm-bif-password`](dreamvm-bif-password.md) — This crate lets the
  standard `bcrypt_elixir` and `argon2_elixir` wrappers run without a C NIF.
- [`dreamvm-bif-zstd`](dreamvm-bif-zstd.md) — The OTP `zstd` stdlib module,
  answered natively over libzstd.
- [`dreamvm-core-code`](dreamvm-core-code.md) — OTP 29 `.beam` chunk loader,
  `BytecodeStream`, `SPACE_LITERAL` materializer, 24-byte `ExportIC`/`MapKeyIC`,
  and 2-generation `(curr, old, pending)` `CodeServer`.
- [`dreamvm-gc`](dreamvm-gc.md) — the per-process heap, generational collection
  policy, mutable root contract, resource cleanup hook, and GC accounting.
- [`dreamvm-ir`](dreamvm-ir.md) — `dreamvm-ir` turns a structurally loaded BEAM
  module into the typed instruction and metadata shape used by DREAM's
  interpreter and JIT.
- [`dreamvm-persistent-term`](dreamvm-persistent-term.md) — This crate
  implements OTP's `persistent_term` BIFs over a table owned by one DREAM VM.
- [`dreamvm-process`](dreamvm-process.md) — DREAM's process lifecycle state and
  the operations that make processes interact: spawning, message delivery,
  links, monitors, exits, registered names, aliases,….

### Layer 7

- [`dreamvm`](dreamvm.md) — `dreamvm` assembles the low-level bytecode VM.
- [`dreamvm-boot-image`](dreamvm-boot-image.md) — the deterministic, versioned
  envelope for pre-lowered modules paired with an exact embedded runtime
  archive.
- [`dreamvm-code-server`](dreamvm-code-server.md) — the code available to one
  DREAM VM.
- [`dreamvm-config`](dreamvm-config.md) — `dreamvm-config` parses and combines
  configuration used while a VM starts.
- [`dreamvm-core-actor`](dreamvm-core-actor.md) — 128-byte cache-aligned
  `ActorHot`, generational `PidSlotDirectory`, MPSC `SignalEnvelope` +
  `SchedulerDoorbell`, `LocalTimerWheel`, `PortTable` + `IoTrapHost`, and
  `FlightRing`.
- [`dreamvm-ets`](dreamvm-ets.md) — Erlang Term Storage for a DREAM VM.
- [`dreamvm-interp`](dreamvm-interp.md) — `dreamvm-interp` executes lowered
  `DreamModule` instructions for one BEAM process at a time.
- [`dreamvm-logging`](dreamvm-logging.md) — `dreamvm-logging` connects OTP's
  logger to DREAM's host diagnostics.
- [`dreamvm-native-statepoint`](dreamvm-native-statepoint.md) — DREAM's
  backend-neutral, data-only contract for native statepoint descriptors and
  fail-closed descriptor verification.
- [`dreamvm-node-substrate`](dreamvm-node-substrate.md) —
  `dreamvm-node-substrate` connects native host code to the VM-owned process
  runtime.
- [`dreamvm-port`](dreamvm-port.md) — Erlang ports: the BEAM boundary for child
  processes, inherited file descriptors, and linked-in drivers.
- [`dreamvm-rust-process`](dreamvm-rust-process.md) — This crate hosts Rust
  values as DREAM processes.
- [`dreamvm-sched`](dreamvm-sched.md) — the runtime composition point between
  DREAM's process model and its optional BEAM engine.

### Layer 8

- [`dreamvm-bif-pg`](dreamvm-bif-pg.md) — Provides the BIF surface for OTP's
  `:pg` (process groups) module over the VM's installed
  process-group host.
- [`dreamvm-build`](dreamvm-build.md) — `dreamvm-build` packages an
  already-compiled OTP application directory for embedding in a Rust
  executable.
- [`dreamvm-core-exec`](dreamvm-core-exec.md) — single-loop `run_turn`
  bytecode interpreter, `MultiSchedulerPool` / `SimCluster` /
  `SchedulerRuntime`, and all 5 polyglot Rust process homes.
- [`dreamvm-core-jit`](dreamvm-core-jit.md) — Cranelift register-pinned JIT
  compiler, zero-stackmap pre-callout sync, `ExportIC` native calls,
  `FuncJitSlot` warmup tiering, and audited W^X `safe_loader`.
- [`dreamvm-distribution`](dreamvm-distribution.md) — DREAM's Erlang
  distribution wire layer.
- [`dreamvm-host-runtime`](dreamvm-host-runtime.md) — `dreamvm-host-runtime`
  connects DREAM's scheduler-owned process state to Rust application code and
  native host services.
- [`dreamvm-jit-cranelift`](dreamvm-jit-cranelift.md) — `dreamvm-jit-cranelift`
  compiles supported `dreamvm-ir::DreamModule` regions to native code with
  Cranelift.

### Layer 9

- [`dreamvm-cli`](dreamvm-cli.md) — the `dreamvm` executable: DREAM's
  process-level composition crate.
- [`dreamvm-code-server-cluster`](dreamvm-code-server-cluster.md) — The
  cross-node hot code reload coordinator: a two-phase-commit (2PC) protocol
  that turns DREAM's per-node atomic module swap into a cluster-wide *eventual*
  one.
- [`dreamvm-node`](dreamvm-node.md) — `dreamvm-node` coordinates Erlang
  distribution for one DREAM VM.

### Layer 10

- [`dreamvm-liveview`](dreamvm-liveview.md) — The Rust surface for Phoenix
  LiveView applications whose application code is 100% Rust.
- [`dreamvm-native`](dreamvm-native.md) — the public Rust SDK for native
  services and embedded DREAM applications.

### Outside the layer graph

- [`dreamvm-acceptance`](dreamvm-acceptance.md) — DREAM's whole-system test
  harness.
- [`dreamvm-bif-macro`](dreamvm-bif-macro.md) — the `#[bif]` attribute used to
  expose Rust functions as BEAM built-in functions.
- [`dreamvm-liveview-macro`](dreamvm-liveview-macro.md) — Proc-macros for
  `dreamvm-liveview` (see that crate's scope doc and
  `docs/design/rust-liveview.md`).
- [`dreamvm-nif-derive`](dreamvm-nif-derive.md) — the derive macros and
  attributes behind DREAM's typed Rust/BEAM codec: `Encode`, `Decode`,
  `Request`, `resource`, `beam_module`, `app_env`.
- [`dreamvm-rustler-macros`](dreamvm-rustler-macros.md) — Rustler's macro names
  emitting DREAM constructs, so an unmodified Rustler crate compiles against
  the shim.
- [`dreamvm-rustler-shim`](dreamvm-rustler-shim.md) — A `rustler`-named drop-in
  compatibility shim so an **unmodified** high-level Rustler 0.37.4 NIF crate
  compiles and runs on DREAM within the supported profile below.
- [`dreamvm-test`](dreamvm-test.md) — the public test facade for code that
  crosses the Rust and BEAM boundary.
- [`dreamvm-test-epmd`](dreamvm-test-epmd.md) — `dreamvm-test-epmd` gives
  distribution tests a private EPMD daemon.
- [`dreamvm-test-fixtures`](dreamvm-test-fixtures.md) — `dreamvm-test-fixtures`
  stores the committed `.beam` modules used throughout DREAM's tests.
- [`dreamvm-test-harness`](dreamvm-test-harness.md) — shared integration-test
  support for the DREAM workspace.
- [`dreamvm-test-macro`](dreamvm-test-macro.md) — the `#[dreamvm_test::test]`
  attribute re-exported by `dreamvm-test`.
- [`dreamvm-test-toolchain`](dreamvm-test-toolchain.md) —
  `dreamvm-test-toolchain` gives workspace tests one way to find and inspect
  installed OTP and Elixir toolchains.
- [`xtask`](xtask.md) — binary-only: it has no `[lib]` target and no library
  consumers.
