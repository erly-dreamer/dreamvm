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
[architecture overview](../design/architecture.md) for the tiers.

### Layers 0 to 3 (`erly-*` foundations)

- [`erly-symbols`](erly-symbols.md): canonical BEAM identity vocabulary (`Atom`,
  `Pid`, `Port`, `Ref`, `NodeName`, `Mfa`, `Fun`) and representation-neutral
  `phash`/`phash2` hashing.
- [`erly-etf`](erly-etf.md): Erlang External Term Format wire codec, packet
  framing (`decode_packet`), `file:consult` term parsing, `ei` text codecs, and
  `io_lib` formatting.
- [`erly-beam`](erly-beam.md): `.beam` container and OTP 29 chunk reader,
  bytecode disassembler, `.ez` archive reader, and multi-OTP companion module
  synthesis.
- [`erly-release`](erly-release.md): OTP release metadata parsers (`.app`,
  `.appup`, `.relup`, `.boot`, `sys.config`, `vm.args`, `RELEASES`) and Mix,
  rebar3, and Gleam project discovery.
- [`erly-syntax`](erly-syntax.md): sans-I/O Erlang abstract forms, Core Erlang,
  `-spec`/`@spec` ASTs, Elixir `Dbgi`, Gleam `.cache` readers, behaviours, and
  structural BEAM diffing.
- [`erly-source`](erly-source.md): lossless `rowan` and `tree-sitter` concrete
  syntax trees for Erlang, Elixir, and Gleam source code plus ExDoc rendering.
- [`erly-types`](erly-types.md): BDD-backed set-theoretic gradual type lattice
  and `-spec` lowering.
- [`erly-types-stdlib`](erly-types-stdlib.md): generated OTP standard-library,
  `kernel`, and preloaded signature corpus over `erly-types`.
- [`erly-crashdump`](erly-crashdump.md): zero-copy `erl_crash.dump` reader, text
  encoder, and structured CBOR crashdump schema.
- [`erly-storage`](erly-storage.md): offline readers and writers for ETS
  `tab2file` snapshots, DETS v9 files, `disk_log` logs, and Mnesia schemas.
- [`erly-trace`](erly-trace.md): sans-I/O BEAM trace event models, `ttb`
  captures, profiler aggregators (`cprof`, `eprof`, `fprof`, `msacc`), `cover`
  chunks, and `instrument` allocator snapshots.
- [`erly-epmd`](erly-epmd.md): Erlang Port Mapper Daemon protocol codecs, cookie
  discovery, and optional blocking/Tokio clients and embedded EPMD daemon.
- [`erly-dist`](erly-dist.md): Erlang distribution handshake, control/payload
  framing, blocking/Tokio/TLS/QUIC transports, connection pooling, and typed RPC
  drivers.
- [`erly-inspect`](erly-inspect.md): read-only live BEAM node and cluster
  inspection codecs, remote trace/profiler sessions, and nanny-lease anchors.

### Layer 4

- [`dreamvm-alloc`](dreamvm-alloc.md): counts each VM's heap allocations by
  memory category for `erlang:memory`.
- [`dreamvm-os-signal`](dreamvm-os-signal.md): the process-wide owner of OS
  signal dispositions, its dispatcher thread, and Rust signal traps.
- [`dreamvm-core-word`](dreamvm-core-word.md) — canonical 64-bit tagged words,
  space tags, boxed headers, VM atom and node-identity tables, and the
  `erly-symbols` identity bridge.

### Layer 5

- [`dreamvm-core-heap`](dreamvm-core-heap.md) — generational per-actor
  `RegionOwner` Cheney GC, `OriginAlloc`, `FlatMap`/`HAMT`, binaries and
  `BsCreateBin`, `BigInt`, OTP 29 term comparison, cold resources,
  `SPACE_DETACHED` ETS, and zero-AST `etf_wire`.
- [`dreamvm-etf`](dreamvm-etf.md) — DREAM's boundary for the Erlang external
  term format (ETF).
- [`dreamvm-nif`](dreamvm-nif.md) — DREAM's typed Rust/BEAM conversion layer.
- [`dreamvm-resources`](dreamvm-resources.md) — the sans-I/O home for native
  resource lifecycles and small pieces of VM-owned coordination state that
  several higher layers share.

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
- [`dreamvm-core-bif`](dreamvm-core-bif.md) — zero-`dyn`, single-register
  `BifRet<'call>` ABI, `CORE_BIF_TABLE` / `EXT_STDLIB_BIF_TABLE`, and zero-copy
  Rustler `0.37.4` bridge.
- [`dreamvm-core-code`](dreamvm-core-code.md) — OTP 29 `.beam` chunk loader,
  `BytecodeStream`, `SPACE_LITERAL` materializer, 24-byte `ExportIC`/`MapKeyIC`,
  and 2-generation `(curr, old, pending)` `CodeServer`.
- [`dreamvm-embedded-bundles`](dreamvm-embedded-bundles.md): build-time
  embedded OTP and Elixir runtime archives and `mise.toml` toolchain pins.

### Layer 7

- [`dreamvm`](dreamvm.md) — `dreamvm` assembles the low-level bytecode VM.
- [`dreamvm-config`](dreamvm-config.md) — `dreamvm-config` parses and combines
  configuration used while a VM starts.
- [`dreamvm-core-actor`](dreamvm-core-actor.md) — 128-byte cache-aligned
  `ActorHot`, generational `PidSlotDirectory`, MPSC `SignalEnvelope` +
  `SchedulerDoorbell`, `LocalTimerWheel`, `PortTable` + `IoTrapHost`, and
  `FlightRing`.
- [`dreamvm-core-exec`](dreamvm-core-exec.md) — single-loop `run_turn`
  bytecode interpreter, `MultiSchedulerPool` / `SimCluster` /
  `SchedulerRuntime`, and all 5 polyglot Rust process homes.
- [`dreamvm-ets`](dreamvm-ets.md) — Erlang Term Storage for a DREAM VM.
- [`dreamvm-fiber`](dreamvm-fiber.md) — `dreamvm-fiber` runs blocking-style
  Rust process bodies on VM-owned coroutine stacks.
- [`dreamvm-logging`](dreamvm-logging.md) — `dreamvm-logging` connects OTP's
  logger to DREAM's host diagnostics.
- [`dreamvm-port`](dreamvm-port.md) — Erlang ports: the BEAM boundary for child
  processes, inherited file descriptors, and linked-in drivers.

### Layer 8

- [`dreamvm-build`](dreamvm-build.md) — `dreamvm-build` packages an
  already-compiled OTP application directory for embedding in a Rust
  executable.
- [`dreamvm-core-jit`](dreamvm-core-jit.md) — Cranelift register-pinned JIT
  compiler, zero-stackmap pre-callout sync, `ExportIC` native calls,
  `FuncJitSlot` warmup tiering, and audited W^X `safe_loader`.
- [`dreamvm-distribution`](dreamvm-distribution.md) — DREAM's Erlang
  distribution wire layer.
- [`dreamvm-host-runtime`](dreamvm-host-runtime.md) — `dreamvm-host-runtime`
  connects DREAM's scheduler-owned process state to Rust application code and
  native host services.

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
