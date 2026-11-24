# DREAM

DREAM stands for Daniel's Rusty Erlang Abstract Machine: a BEAM virtual machine
written in Rust. It runs Erlang and Elixir applications, and lets Rust services
join them as first-class BEAM processes with pids, mailboxes, links, monitors,
and supervision. It can also run standalone, giving pure Rust applications the
same process model without needing Erlang at all.

The project is pre-1.0 and currently built from source. The supported reference
toolchain is pinned in `mise.toml`; BEAM-compatible behavior is tested against
OTP 29.1.2.

## Why this matters

The BEAM process model gives every unit of work a lightweight, isolated process
with its own mailbox. When a process crashes, only that process dies, and its
supervisor restarts it with clean state. Recovery is a property of how the
system is structured rather than something each piece of code implements, which
is why BEAM systems tend to survive failures nobody planned for. DREAM brings
that model to Rust.

If you are a Rust developer familiar with Tokio, think of DREAM as a runtime
that gives every task a stable identity (pid), a dedicated message queue
(mailbox), and a policy for what happens when it fails (supervisor). Tokio
tasks share memory, so a panic in one can leave shared state inconsistent for
the rest; DREAM processes share nothing, which is what makes restarting one a
complete repair.

### What makes this different

Existing approaches to combining Rust and BEAM (NIFs, ports, and sidecars) all
keep Rust outside the process model, so it cannot be supervised, linked, or
addressed by pid. DREAM puts Rust code inside it, compiled as safe Rust on top
of a `#![forbid(unsafe_code)]` micro-core VM.

|                      | NIF       | Port      | Sidecar   | DREAM    |
|----------------------|-----------|-----------|-----------|----------|
| Has a pid            | No (host) | No        | No        | Yes      |
| Own mailbox          | No        | Binary    | No        | Yes      |
| Links and monitors   | No        | Exit only | No        | Yes      |
| Supervisor restarts  | No        | Yes       | External  | Yes      |
| Crash isolation      | None      | OS proc   | Network   | Process  |
| Call overhead        | ~0        | Pipe      | Network   | Message  |
| Distribution         | No        | No        | Manual    | Built-in |

Key runtime and tooling capabilities built into DREAM:

- **Tiered Cranelift JIT and static `.text` AOT.** Functions tier up dynamically
  through Cranelift JIT compilation with mid-turn OSR, or compile ahead of time
  into static `.text` object files via `dreamvm build --codegen aot|aot-only|aot-closed`
  (omitting Cranelift and `memmap2` in `aot-only` for W^X-locked targets), paired
  with `--shake=modules|deep` dead-code elimination and `.rodata` boot snapshots.
- **Safe-Rust native boundary.** All seven `dreamvm-core-*` VM crates enforce
  `#![forbid(unsafe_code)]`. Rust functions (`#[bif]`) and supported Rustler
  `0.37.4` NIFs link statically into the binary with zero dynamic C `.so`
  loading (`dlopen`).
- **Durable virtual actors (`dreamvm::grain` and `:dreamvm_grain`).** Identity-addressed
  virtual actors (`{GrainType, GrainId}`) activate lazily on first message
  arrival, passivate when idle, separate consistent-hash arbitration from
  directory residence to avoid topology migration storms, fence stale zombies
  with monotonic `GrainEpoch`s and quorum leases, run cycle-safe `CallChain`
  reentrancy, and replay `DurabilityMode::Journal` side effects deterministically.
- **Capability-gated in-process isolates (`dreamvm::sandbox`).** Multi-tenant
  BEAM workloads run inside `ScriptSandbox` and `SandboxedIsolate` instances
  sharing an immutable `PrevalidatedBootImage` while enforcing
  `IsolateMemoryQuota`, bounded atom deltas (`IsolateAtomDeltaPolicy`),
  `IsolateFuelBudget`, and default-deny `VirtualIoRealm` policies.
- **Deterministic simulation and time-travel debugging.** `dreamvm test --sim`
  runs multi-node BEAM clusters deterministically on one thread with virtual-clock
  timeout compression and `ddmin` schedule shrinking into `.sim.cbor` artifacts,
  and `dreamvm debug dap` supports `ShadowRing` frames, `stepBack`,
  `dreamvm incident export`, and `dreamvm bisect`.
- **Interactive Rust + BEAM reload.** `dreamvm dev` reloads changed `.beam` modules
  and Rust crates together with layout-checked native state survival.

### Who is this for?

- Rust developers who want lightweight supervised processes, actor-style
  messaging, and crash isolation.
- Elixir and Erlang teams who want to move work to Rust without giving up
  supervision, distribution, and hot code reloading.
- Mixed teams building applications where some components belong in Rust and
  others in Elixir or Erlang.

[Why DREAM](docs/concepts/why-dream.md) explains the design in more depth, including
when another approach is simpler.

## Get the source

DREAM is built from source as a single self-contained Cargo workspace (`erly-*`
foundations and `dreamvm-*` runtime crates together under `crates/`):

```console
git clone https://github.com/erly-dreamer/dreamvm.git
cd dreamvm
mise install
```

[Getting the source](docs/guides/getting-the-source.md) covers the toolchains
and what to do when a build fails.

## Run a typed Rust service

Run the native counter example:

```console
cargo run --manifest-path examples/native-counter/Cargo.toml
```

The [complete program](examples/native-counter/) starts DREAM inside a Rust
application, spawns a typed Rust *gen server* (a long-lived process that owns
some state and answers requests, the BEAM's standard building block), and calls
it through the public SDK:

```rust
let vm = Vm::start_blocking(VmConfig::new())?;
let node = vm.node();

let counter = node.spawn_service_blocking(
    ServiceSpec::typed(|| Counter { value: 0 }),
)?;
let count: Count = counter.call_blocking(
    Increment { by: 42 },
    std::time::Duration::from_secs(2),
)?;

assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
```

The complete example also sends a typed cast before it prints:

```text
count: 50
shutdown: Drained
```

The example uses DREAM's native process model with no Erlang or Elixir runtime
linked (`actors` profile: pids, mailboxes, supervision, and all three process
homes). `just gate` checks both the program and its dependency graph.

After [building and installing `dreamvm`](docs/guides/install.md), create a new native
project with the same capability:

```console
dreamvm new --native sample-service
cd sample-service
cargo test
```

The generated project carries the exact SDK sources bundled with the `dreamvm`
executable, so it still builds after being copied away from your checkout.

For a new application that keeps Erlang, Elixir, or Gleam beside its Rust code,
choose that language explicitly:

```console
dreamvm new --erlang my-erlang-app
dreamvm new --elixir my-elixir-app
dreamvm new --gleam my-gleam-app
```

These starters include the language project, a typed Rust service, and the
`dream.build.toml` used to assemble them into one executable.

### Four compilation profiles (`dreamvm`)

Start from the unified `dreamvm` crate and select only the capabilities your
binary needs:

```toml
# 1. Pure-Rust local supervised actors (0 BEAM bytecode, 0 JIT, 0 C deps)
dreamvm = { version = "0.1", default-features = false, features = ["actors"] }

# 2. Multi-node distributed pure-Rust actors (TCP Erlang dist + supervision, 0 C deps)
dreamvm = { version = "0.1", default-features = false, features = ["actors", "cluster"] }

# 3. Minimal embedded / sandboxed BEAM interpreter (CoreVm isolates, AOT, unikernels)
dreamvm = { version = "0.1", default-features = false, features = ["beam-core"] }

# 4. Full OTP 29 + Elixir + Cranelift JIT + mTLS + Rustler SDK (default)
dreamvm = "0.1"
```

| Profile | Native processes & supervision | Multi-node distribution | `.beam` execution | C toolchain (`cc`) |
| --- | --- | --- | --- | --- |
| `actors` | Yes (`tokio` by default) | No | No | None (100% pure Rust) |
| `actors, cluster` | Yes (`tokio`) | Yes (pure-Rust TCP; `tls`/`quic` opt-in) | No | None over TCP |
| `beam-core` | Sync `ScriptSandbox` (`tokio` opt-in) | Opt-in (`cluster`) | Yes (pure-Rust `zlib-rs`) | None (100% pure Rust) |
| `full` (default) | Yes (`+ fiber`) | Yes (`+ mTLS` / optional `quic`) | Yes (`+ jit` / `aot`) | Yes (`ring`, `zstd`, `jemalloc`) |

To see how Rust processes map onto the runtime, work through the
[process homes guide](docs/guides/process-homes.md) or run the
[process-homes example](examples/process-homes/).

## Choose an example

Each example is a buildable project with an automated test for the behavior it
teaches.

| If you want to... | Start with | What it shows |
| --- | --- | --- |
| Add restart policy to a Rust service | [Native supervision](examples/native-supervision/) | A failed async worker is replaced behind the same registered name, in pure Rust with no Erlang required. |
| Model keyed entities with durable virtual actors | [Durable grains](examples/durable-grains/) | Lazy identity activation, cycle-safe `CallChain` transfers, deterministic `FsWalGrainStore` effect replay, durable reminders, and schema upcasting in pure Rust. |
| Evaluate untrusted BEAM rules synchronously | [Script sandbox](examples/script-sandbox/) | Tokio-free `beam-core` rule evaluation under `SandboxSurface::PureScript`, CPU fuel limits, and memory quotas. |
| Use an existing Tokio runtime | [Tokio host](examples/tokio-host/) | Async startup, calls, and shutdown while DREAM borrows the host runtime. |
| Choose between async, thread, and fiber processes | [Process homes](examples/process-homes/) | One typed protocol across the three native process styles. |
| Call Erlang or Elixir functions from Rust | [Calling BEAM](examples/calling-beam/) | Typed imports and dynamic eval, the same call from three process homes, and what each failure looks like in Rust. |
| Implement an OTP event handler in Rust | [Native event handler](examples/native-event-handler/) | Scoped Rust callbacks with state and lifecycle owned by the real OTP gen_event process. |
| Call Erlang from Rust and Rust from Erlang | [Embedded rules](examples/embedded-rules/) | A small Erlang application compiled and embedded by Cargo with DREAM's minimal runtime. |
| Develop and reload Elixir from a Rust host | [Embedded Elixir](examples/embedded-elixir/) | Filesystem-backed Elixir code calling a typed Rust service on owned and borrowed Tokio runtimes. |
| Port a Rustler NIF | [Ported NIF](examples/ported-nif/) | One unchanged Elixir wrapper and a shared corpus on stock BEAM/Rustler and DREAM. |
| Add Rust to a Gleam application | [Gleam service](examples/gleam-service/) | A Gleam application starts, calls, and stops an OTP-supervised Rust service. |
| Test a mixed Rust and Erlang component | [Interop testing](examples/interop-testing/) | Live source compilation for small tests and committed `.beam` fixtures with OTP oracle results. |

Rust services linked into a DREAM executable can be started from ordinary
Erlang, Elixir, or Gleam supervision trees. BEAM callers use the normal
`gen_server` protocol; DREAM does not add a separate bridge protocol.

`dreamvm build` assembles mixed-language applications into standalone
executables. The generated Cargo project bundles the matching DREAM SDK
sources, so it can be copied away from the original checkout and built there.
See the [assembly guide](docs/guides/assembly.md) and
[installation requirements](docs/guides/install.md).

## Run Erlang and Elixir

A default source build includes the Erlang and Elixir standard libraries. Build
it and run the committed factorial fixture:

```console
mise install
cargo build --release -p dreamvm-cli
./target/release/dreamvm run \
  crates/dreamvm-test-support/fixtures/factorial.beam \
  factorial:fact/1 20
```

Expected output:

```text
2432902008176640000
```

`mise install` provides the toolchains needed to build the included Erlang and
Elixir standard libraries. The resulting binary does not need a separate Erlang
or Elixir installation to run them.

The CLI also provides `erl`, `erlc`, `escript`, `ct_run`, `dialyzer`, `typer`,
`elixir`, `elixirc`, `iex`, and `mix` compatibility entry points, so an
existing Mix or rebar3 workflow runs on DREAM without being rewritten. See the
[installation guide](docs/guides/install.md) before placing them on `PATH`.

The [BEAM compatibility matrix](docs/reference/beam-compat-matrix.md) records what is
supported, module by module.

## Rust and BEAM together

The Rust SDK is designed around a few rules:

- Rust and BEAM code exchange ordinary BEAM terms and process messages.
- Values such as pids and references compose across spawning, receiving, and
  sending without implementation-specific wrappers.
- Runtime capabilities are explicit through `Node`, `Fiber`, and native call
  contexts.
- Blocking, suspension, cancellation, and shutdown behavior are visible in the
  API contract.
- External projects depend on the `dreamvm` SDK rather than DREAM's internal crates.

Start with [your first DREAM service](docs/guides/getting-started.md). The
[guides index](docs/guides/README.md) routes Rust-first and BEAM-first
workflows, from the process model through testing, assembly, and deployment.

## Current status

DREAM can boot OTP and Elixir applications, run Phoenix LiveView, participate
in distributed clusters, and execute mixed Rust/BEAM acceptance scenarios. It
also has unresolved compatibility, packaging, performance, and Rust interop
work. Treat it as a project to evaluate and pilot, not a drop-in production
default.

For the verified end-to-end scenarios and the test or example that proves each,
see [What works end-to-end today](docs/reference/what-works.md).

Read [known limitations](docs/reference/known-limitations.md) before evaluating DREAM for
a real deployment. Compatibility claims should be backed by a differential or
acceptance test; differences from the pinned OTP behavior are bugs unless they
are documented additive extensions.

## Documentation

The [Guides](docs/guides/README.md) are the primary learning path.

- [Documentation index](docs/README.md)
- [Guides](docs/guides/README.md)
- [Getting the source](docs/guides/getting-the-source.md)
- [Glossary](docs/reference/glossary.md)
- [Why DREAM](docs/concepts/why-dream.md)
- [Installation](docs/guides/install.md)
- [Known limitations](docs/reference/known-limitations.md)
- [BEAM compatibility](docs/reference/beam-compat-matrix.md)
- [Rust interop](docs/reference/rust-sdk/README.md)
- [Architecture](docs/design/architecture.md)

## Contributing

Read [AGENTS.md](AGENTS.md) and the
[repository orientation](docs/process/bootstrap.md) before changing the VM. The
canonical checks are:

```console
just gate
just preflight
```

`just gate` is required before each commit. `just preflight` prepares and
verifies its release prerequisites, then runs the full workspace build, nextest
suite, doctests, Rust SDK consumer modes, launcher differential, and integrity
checks. A fresh checkout needs one toolchain setup command before the first
preflight:

```console
mise install
just preflight
```

## License

Apache-2.0 (see [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE); contributions
follow the inbound `Apache-2.0 OR MIT` clause in
[`CONTRIBUTING.md`](CONTRIBUTING.md)).
