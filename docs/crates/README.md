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
- [`dreamvm-core-word`](dreamvm-core-word.md) — canonical 64-bit tagged words,
  space tags, boxed headers, VM atom and node-identity tables, and the
  `erly-symbols` identity bridge.

### Layer 5

- [`dreamvm-core-heap`](dreamvm-core-heap.md) — generational per-actor
  `RegionOwner` Cheney GC, `OriginAlloc`, `FlatMap`/`HAMT`, binaries and
  `BsCreateBin`, `BigInt`, OTP 29 term comparison, cold resources,
  `SPACE_DETACHED` ETS, and zero-AST `etf_wire`.
- [`dreamvm-core-bif`](dreamvm-core-bif.md) — zero-`dyn`, single-register
  `BifRet<'call>` ABI, `CORE_BIF_TABLE`, `CoreBifTableContribution` collection,
  and zero-copy Rustler `0.37.4` bridge.
- [`dreamvm-etf`](dreamvm-etf.md) — DREAM's boundary for the Erlang external
  term format (ETF).
- [`dreamvm-nif`](dreamvm-nif.md) — DREAM's typed Rust/BEAM conversion layer.
- [`dreamvm-resources`](dreamvm-resources.md) — the sans-I/O home for native
  resource lifecycles, OS signal disposition ownership (`os_signal`, `signal`
  feature), and shared VM coordination state.

### Layer 6

- [`dreamvm-bif-crypto`](dreamvm-bif-crypto.md) — native `crypto`,
  `public_key`, `password` (`bcrypt_elixir` / `argon2_elixir`), and `zstd`
  BIF/NIF leaves behind modular features (`crypto`, `password`, `zstd`).
- [`dreamvm-bif-stdlib`](dreamvm-bif-stdlib.md) — `erlang`, `lists`, `maps`,
  `erts_internal`, `erts_debug`, `os`, `code`, `re`, safe pure-Rust `zlib-rs`
  `zlib` codecs, `asn1`, `json` (`jiffy`), `atomics`, `prim_buffer`, and
  `prim_tty` BIF implementations.
- [`dreamvm-core-code`](dreamvm-core-code.md) — OTP 29 `.beam` chunk loader
  (gated behind `default = ["loader"]`), `BytecodeStream`, `SPACE_LITERAL`
  materializer, 24-byte `ExportIC`/`MapKeyIC`, 2-generation `(curr, old,
  pending)` `CodeServer`, and canonical `mise.toml` toolchain pins.
- [`dreamvm-embedded-bundles`](dreamvm-embedded-bundles.md): build-time
  embedded OTP and Elixir runtime archives.

### Layer 7 (`check-layers` 13)

- [`dreamvm-bif-io`](dreamvm-bif-io.md): modular OS I/O, filesystem (`fs`),
  networking (`net`), `os_mon`, and Erlang port driver (`ports`) BIFs.
- [`dreamvm-core-actor`](dreamvm-core-actor.md): 128-byte cache-aligned
  `ActorHot`, generational `PidSlotDirectory`, MPSC `SignalEnvelope` and
  `SchedulerDoorbell`, `LocalTimerWheel`, `PortTable` and `IoTrapHost`,
  `FlightRing`, durable virtual actor substrate (`grain`), and sans-I/O OTP
  protocol state machines (`substrate`, `genserver`, `supervisor`).
- [`dreamvm-core-exec`](dreamvm-core-exec.md): single-loop `run_turn`
  bytecode interpreter, `MultiSchedulerPool` / `SimCluster` /
  `SchedulerRuntime`, and all 5 polyglot Rust process homes.
- [`dreamvm-ets`](dreamvm-ets.md): Erlang Term Storage for a DREAM VM.
- [`dreamvm-fiber`](dreamvm-fiber.md): runs blocking-style Rust process bodies
  on VM-owned coroutine stacks.

### Layer 8 (`check-layers` 14)

- [`dreamvm-cluster`](dreamvm-cluster.md): Erlang distribution wire framing,
  `CoreDreamNode` / `CoreDistributionRuntime`, EPMD service leasing, TLS CN/SAN
  pinning, multi-stream QUIC transport, and optional 2PC cross-node `.beam` code
  reload (`beam-reload`).
- [`dreamvm-core-jit`](dreamvm-core-jit.md): Cranelift register-pinned JIT and
  `.text` AOT compiler, zero-stackmap pre-callout sync, `ExportIC` native calls,
  `FuncJitSlot` warmup tiering, and audited W^X `safe_loader`.

### Layer 9 (`check-layers` 15)

- [`dreamvm-build`](dreamvm-build.md): packages compiled OTP applications and
  build-time `.rodata` snapshots for embedding in a Rust executable.
- [`dreamvm-host-runtime`](dreamvm-host-runtime.md): unified VM assembly,
  Rust process homes, `TypedGenServer` and supervision, `CoreVm` (`core_vm`),
  sandboxed isolates (`isolate`), `.rodata` boot snapshots (`snapshot`),
  distributed `NamedVm` / `VmCluster` (`embedded_node`), configuration parsing
  (`config`), structured logging and CBOR crashdumps (`logging`), and dev-only
  pinned `dlopen` hot-reload (`dev_reload`).
- [`dreamvm-runner`](dreamvm-runner.md): lean deployed runtime entrypoint,
  compatibility launcher, and daemon runner for `dreamvm build` executables.

### Layer 10 (`check-layers` 16)

- [`dreamvm`](dreamvm.md): DREAM's flagship public Rust SDK and embeddable BEAM
  VM facade across the four canonical compilation profiles (`actors`,
  `actors + cluster`, `beam-core`, and `full`).
- [`dreamvm-cli`](dreamvm-cli.md): the `dreamvm` workstation CLI executable.
- [`dreamvm-liveview`](dreamvm-liveview.md): the Rust surface for Phoenix
  LiveView applications whose application code is 100% Rust.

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
  crosses the Rust and BEAM boundary (including embedded OTP/Elixir toolchain
  discovery and the differential-oracle harness).
- [`dreamvm-test-macro`](dreamvm-test-macro.md) — the `#[dreamvm_test::test]`
  attribute re-exported by `dreamvm-test`.
- `dreamvm-test-support` — internal workspace test fixtures, private EPMD
  daemon guard, and live-OTP test harness (dev-only; not published).
- [`xtask`](xtask.md) — binary-only: it has no `[lib]` target and no library
  consumers.
