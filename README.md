# DREAM

DREAM stands for Daniel's Rusty Erlang Abstract Machine: a BEAM virtual machine
written in Rust. It runs Erlang, Elixir, and Gleam applications and lets Rust
services join them as native BEAM processes with pids, mailboxes, links,
monitors, and supervision. It can also run standalone as a Rust library, giving
Rust applications the same actor model and virtual actors directly through
Cargo.

The project is pre-1.0 (`0.1.0-dev`) and currently built from source. The
supported reference toolchain is pinned in `mise.toml`; BEAM-compatible
behavior is tested continuously against OTP 29.1.2.

## Why this matters

The BEAM process model gives every unit of work a lightweight, isolated process
with its own mailbox. When a process crashes, the crash stays isolated unless
processes are linked, and its supervisor restarts the failed child with clean
state according to its restart policy. Recovery is a property of how the system
is structured rather than something each piece of code implements, which is why
BEAM systems survive failures nobody planned for. DREAM brings that model to
Rust and runs Erlang, Elixir, and Gleam alongside it.

If you are a Rust developer familiar with Tokio, think of DREAM as a runtime
that gives every worker a stable identity (`Pid`), a dedicated message queue
(`mailbox`), and a policy for what happens when it fails (`SupervisorSpec`).
In shared-memory async Rust, a task panic can leave shared application state
partially updated or poison a `std::sync::Mutex` for other tasks. Each DREAM
process owns isolated VM-managed state, so a supervisor restart rebuilds that
process cleanly from fresh state. Native Rust code remains responsible for any
host state it shares directly. See
[trust and isolation](docs/concepts/trust-and-isolation.md).

### What makes this different

A NIF runs inside its caller's BEAM process, a BEAM port connects to an external
program, and a sidecar runs as a separate service. DREAM can run Rust code as a
BEAM process with its own pid and mailbox, and compiles native functions and
Rustler crates statically into the same binary.

|                      | NIF       | Port       | Sidecar   | DREAM    |
|----------------------|-----------|------------|-----------|----------|
| Has a pid            | No (host) | No         | No        | Yes      |
| Own mailbox          | No        | No         | No        | Yes      |
| Links and monitors   | No        | Yes (port) | No        | Yes      |
| Supervisor restarts  | No        | Yes        | External  | Yes      |
| Crash isolation      | None      | OS proc    | Network   | Process  |
| Call overhead        | ~0        | Pipe       | Network   | Message  |
| Distribution         | No        | No         | Manual    | Built-in |

What you can build with DREAM:

- **Supervised Rust actors and process homes.** Give Rust workers isolated
  state, typed request/reply protocols (`TypedGenServer`), links, monitors, and
  supervision trees across async processes (futures that DREAM's schedulers
  poll, with Tokio supplying timers and I/O), bounded OS thread pools, and
  optional coroutine fibers.
- **Durable keyed virtual actors (grains).** Model accounts, workflows, device
  twins, or sessions by logical ID in Rust, Elixir (`DreamVM.Grain`), or Erlang
  (`:dreamvm_grain`). Grains activate on first message and support opt-in
  journal or snapshot durability, same-call-chain reentrancy
  (`ReentrancyPolicy::CallChain`), `idle_timeout` unloading, recorded
  side-effect replay, and live cluster migration.
- **Two-way Rust, Elixir, Erlang, and Gleam interop.** Call BEAM modules from
  Rust with checked `#[beam_module]` wrappers, call statically linked Rust
  `#[bif(typed)]` functions from BEAM, compile and link Rustler 0.37.4 crates
  using supported APIs without source changes (see the
  [Rustler compatibility report](docs/reference/rustler-compatibility-report.md)),
  and supervise Rust services from OTP via `DreamVM.Native.spawn_link/2,3`.
- **Phoenix and typed Rust LiveViews.** Run unmodified Phoenix applications and
  author high-throughput LiveViews in typed Rust with compile-time checked
  `heex!` and `heex_svg!` templates. Add `dreamvm-liveview = "0.1"` to
  your Rust crate. [Rust LiveView SDK](https://github.com/erly-dreamer/dreamvm-liveview)
- **Capability-gated script sandboxes and isolates.** Evaluate tenant-supplied
  `.beam` rules synchronously on the calling Rust thread (`ScriptSandbox`) or in
  multi-process `VmIsolate` sandboxes with capability allowlists, reduction
  fuel, memory and atom caps, and audit sinks.
- **Tiered JIT, ahead-of-time native binaries, and live reload.** Run BEAM
  bytecode with a tiered Cranelift JIT, assemble single-file executables
  (`build/<name>`) with `dreamvm build --codegen aot-closed --shake=deep --snapshot`,
  and reload BEAM and Rust code together in `dreamvm dev`.
- **Deterministic simulation, time-travel debugging, and observability.**
  Reproduce multi-node races on a single thread with virtual time and automatic
  shrinking (`dreamvm test --sim`), step backward in `dreamvm debug dap` or
  `dreamvm debug replay`, export incident bundles (`dreamvm debug export`),
  bisect regressions (`dreamvm debug bisect`), and query crashdumps
  (`dreamvm inspect crashdump`).

[Explore all features](docs/features.md) for a capability-by-capability tour
with runnable code excerpts and direct starting links.

### Who this is for

- Rust developers who want lightweight supervised processes, durable virtual
  actors, script sandboxing, and actor-style messaging while keeping their own
  `main()` and Tokio runtime.
- Elixir, Phoenix, Gleam, and Erlang teams who want statically linked Rust speed
  and single-binary packaging while keeping supervision, distribution, and live
  reload.
- Systems and platform teams building distributed services or multi-tenant rule
  engines that need deterministic cluster simulation and fine-grained
  observability.

### When another approach is simpler

DREAM is not the right fit for every project. Consider a simpler tool first
when:

- **Plain Tokio tasks and channels already fit your Rust app.** If your
  application only needs async I/O, request-scoped tasks, and ordinary `Result`
  error propagation without supervision trees, remote mailboxes, or BEAM
  interop, standard Tokio has less surface area and fewer concepts to learn.
- **You run a pure Erlang or Elixir app that depends on third-party C NIF `.so`
  libraries.** Stock Erlang/OTP is mature, widely packaged, and loads dynamic C
  shared libraries natively. DREAM links native extensions statically and does
  not dynamically load arbitrary C `.so` NIFs.
- **You need kernel-enforced isolation against hostile native code.** DREAM's
  in-process `ScriptSandbox` and `VmIsolate` bound capabilities, CPU fuel,
  memory, atoms, and virtual I/O for BEAM bytecode, not hostile native machine
  code or OS-level exploits. Run untrusted native workloads in separate OS
  processes, containers, or microVMs.

## Get the source and build the CLI

DREAM is built from source as a single self-contained Cargo workspace (`erly-*`
foundations and `dreamvm-*` runtime crates together under `crates/`):

```console
git clone https://github.com/erly-dreamer/dreamvm.git
cd dreamvm
mise install
mise exec -- cargo install --path crates/dreamvm-cli --locked
```

This installs the `dreamvm` binary onto your Cargo `PATH` (or run
`mise exec -- cargo run --release -p dreamvm-cli -- ...` from the repository
root without installing). [Build from source](docs/guides/install.md#build-from-source)
covers toolchain setup and troubleshooting.

## Run a typed Rust service

Run the rate limiter example from its project directory:

```console
cd examples/01-rust-rate-limiter
dreamvm run
```

To run the same example directly with Cargo instead of the `dreamvm` CLI, run
`cargo run` from inside `examples/01-rust-rate-limiter`. The walkthrough
starts DREAM on the program's own Tokio runtime, spawns one rate limiter
process per workspace, spends tokens until one workspace has to wait, tops it
up with a cast, and stops DREAM while the host runtime keeps running (the retry
delay depends on timing):

```text
Step 1: started one rate limiter process each for acme and globex
Step 2: acme burst 1: Allowed { remaining: 3 }
Step 2: acme burst 2: Allowed { remaining: 1 }
Step 2: acme burst 3: RetryAfterMs(9999)
Step 2: globex is unaffected: Allowed { remaining: 4 }
Step 3: after a burst grant, acme gets Allowed { remaining: 3 }
Step 4: DREAM stopped (Drained); host runtime still running: true
```

The core of the [complete example](examples/01-rust-rate-limiter/) is a typed
Rust *gen server* (a long-lived process that owns state and answers requests
one turn at a time). `Vm` owns DREAM's schedulers and graceful shutdown;
`vm.node()` returns a cheap, cloneable `Node` handle for spawning and calling
processes:

```rust,ignore
// From examples/01-rust-rate-limiter/src/main.rs
let vm = Vm::start(VmConfig::new().tokio_handle(tokio::runtime::Handle::current())).await?;
let node = vm.node().clone();

// A bucket of 5 tokens that refills one token every 10 seconds.
let acme = node
    .spawn_service(ServiceSpec::typed(|| RateLimiter::new(5, Duration::from_secs(10))))
    .await?;

let decision = acme.call(CheckQuota { cost: 2 }, Duration::from_secs(2)).await?;
assert_eq!(decision, QuotaDecision::Allowed { remaining: 3 });

acme.cast(GrantBurstCredits { credits: 4 }).await?;
assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
```

After [building and installing `dreamvm`](docs/guides/install.md), scaffold a
new project configured with `dreamvm.toml`:

```console
dreamvm new --native sample-service
dreamvm new --elixir my-elixir-app
dreamvm new --erlang my-erlang-app
dreamvm new --gleam my-gleam-app
```

Each starter includes a `dreamvm.toml` manifest, so the project commands work
from inside the directory without flags. `dreamvm new` prints the next steps:
the native starter is a Rust library, so run its tests with `dreamvm test`.
For a mixed starter, `dreamvm build` writes `build/<name>` (hyphens in the
directory name become underscores), and `./build/<name> run` starts it.

### Four compilation profiles (`dreamvm`)

Depend on the unified `dreamvm` crate and select the profile that matches your
application. Until `0.1.0` publishes to crates.io, external projects point to a
checkout (`path = "../dreamvm/crates/dreamvm"`) or Git repository
(`git = "https://github.com/erly-dreamer/dreamvm"`):

```toml
[dependencies]
# Select one profile: "actors", ["actors", "cluster"], "beam-core", or default ("full")
dreamvm = { path = "../dreamvm/crates/dreamvm", default-features = false, features = ["actors"] }
```

| Profile | Capabilities | Toolchain |
| --- | --- | --- |
| `actors` | Supervised Rust actors, PIDs, mailboxes, links, monitors, `Async` + `Thread` homes (optional `fiber`, `grains`) | Rust only |
| `actors, cluster` | Multi-node Rust actors over Erlang distribution TCP (optional `tls`, `quic`, `grains`) | Rust only (`tls`/`quic` add crypto build steps) |
| `beam-core` | Synchronous `.beam` interpreter on the calling thread, `ScriptSandbox`, `VmIsolate` (optional `aot`, `jit`, `grains`) | Rust only |
| `full` (default) | OTP 29.1.2, Elixir 1.20.5, Gleam 1.19.2, Cranelift JIT/AOT, ETS, ports, mTLS, grains, Rustler 0.37.4 shim, `dev-reload` | Rust plus C toolchain |

## Choose an example

Every example under `examples/` carries a `dreamvm.toml`, a five-section
`README.md`, and automated tests. Browse the progressive tracks in
[`examples/README.md`](examples/README.md), or start with the scenario closest
to your project:

| Track | Example | What it shows |
| --- | --- | --- |
| Pure Rust | [01-rust-rate-limiter](examples/01-rust-rate-limiter/) | Typed `TypedGenServer` calls and casts, clean shutdown, and lending an existing Tokio runtime. |
| Pure Rust | [02-rust-supervised-workers](examples/02-rust-supervised-workers/) | `SupervisorSpec` restart intensity, `ProcessExit`, and automatic recovery behind a registered name. |
| Pure Rust | [03-rust-process-homes](examples/03-rust-process-homes/) | Running one protocol across `Async`, bounded `Thread`, and `Fiber` process homes. |
| Pure Rust | [04-rust-durable-grains](examples/04-rust-durable-grains/) | Keyed virtual actors with `FsWalGrainStore`, `RequestId` deduplication, `effect` replay, reminders, and schema upcasting. |
| Sandboxing | [05-sandboxed-tenant-rules](examples/05-sandboxed-tenant-rules/) | Synchronous `ScriptSandbox` evaluation with `PureScript` allowlists, reduction fuel, memory quotas, and audit sinks. |
| Polyglot | [06-rust-and-elixir-services](examples/06-rust-and-elixir-services/) | Two-way Rust and Elixir interop, `#[beam_module]` imports, `Resource<T>`, `#[derive(Inspect)]`, and `dreamvm dev` live reload. |
| Polyglot | [07-rust-bifs-and-rustler-nifs](examples/07-rust-bifs-and-rustler-nifs/) | Statically linked `#[bif(typed)]` functions and an unchanged Rustler 0.37.4 NIF running on both DREAM and stock OTP. |
| Polyglot | [08-elixir-durable-grains](examples/08-elixir-durable-grains/) | Persisted Elixir virtual actors with `use DreamVM.Grain`, `storage_dir`, and recorded effect replay. |
| Polyglot | [09-gleam-and-rust-workers](examples/09-gleam-and-rust-workers/) | Gleam OTP application starting and calling a supervised Rust worker via `#[term(tuple)]` and `dreamvm_native:spawn_link/3`. |
| Sandboxing | [10-multi-tenant-isolates](examples/10-multi-tenant-isolates/) | Two `VmIsolate` tenants with independent fuel and memory caps, resumable calls, and an ETF message bridge. |
| Distributed | [11-distributed-cluster-and-grains](examples/11-distributed-cluster-and-grains/) | Three-node `VmCluster` with live grain migration (`migrate_to`) and availability branch merging (`reconcile_branches`). |
| Testing | [12-deterministic-sim-and-chaos](examples/12-deterministic-sim-and-chaos/) | Single-thread multi-node simulation (`dreamvm test --sim`), `[[test.sim]]` chaos faults, and `.sim.cbor` replay. |
| Operations | [13-single-binary-and-ops](examples/13-single-binary-and-ops/) | Single-binary packaging (`dreamvm build`), live snapshots, `dreamvm top`, and `dreamvm inspect crashdump`. |
| Standalone | [14-standalone-erly-inspector](examples/14-standalone-erly-inspector/) | Offline `.beam` and ETF inspection using standalone `erly-*` crates directly from Rust. |

## Run Erlang and Elixir

A default source build includes the Erlang and Elixir standard libraries. From
the repository root, run the committed factorial fixture with the installed
`dreamvm` CLI:

```console
dreamvm run \
  crates/dreamvm-test-support/fixtures/factorial.beam \
  factorial:fact/1 20
```

Expected output:

```text
2432902008176640000
```

The CLI also ships compatibility launchers (`erl`, `erlc`, `escript`, `ct_run`,
`dialyzer`, `typer`, `run_erl`, `to_erl`, `heart`, `erl_call`, `elixir`,
`elixirc`, `iex`, and `mix`) via `dreamvm link`, plus `dreamvm check [--lint]`
for config, Rust boundary lints, and BEAM spec verification. See the
[installation guide](docs/guides/install.md) and
[CLI reference](docs/reference/dreamvm-cli.md).

## Current status

DREAM runs OTP and Elixir applications, Phoenix LiveView, distributed clusters,
durable grains, script sandboxes, and mixed Rust/BEAM workloads. It is pre-1.0
software with open compatibility, packaging, performance, and SDK work; treat it
as a runtime to evaluate and pilot rather than a drop-in production default.

See [Features](docs/features.md) for what ships today,
[BEAM compatibility matrix](docs/reference/beam-compat-matrix.md) for per-module
coverage, [OTP implementation differences](docs/reference/otp-implementation-differences.md)
for intentional internal choices, and
[known limitations](docs/reference/known-limitations.md) before deploying.

## Documentation

- [Explore all features](docs/features.md)
- [Documentation index](docs/README.md)
- [Guides](docs/guides/README.md)
- [Concepts](docs/concepts/README.md)
- [Reference](docs/reference/README.md)
- [Installation](docs/guides/install.md)
- [Glossary](docs/reference/glossary.md)
- [BEAM compatibility](docs/reference/beam-compat-matrix.md)
- [Known limitations](docs/reference/known-limitations.md)
- [Rust SDK reference](docs/reference/rust-sdk/README.md)

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md) before
changing the VM. The canonical checks are:

```console
just gate
just preflight
```

`just gate` checks integrated candidates before landing; `just preflight` runs
the full local CI sweep (preparing release prerequisites, building the
workspace, and running nextest, doctests, Rust SDK consumer modes, launcher
differential, and integrity checks). On a fresh checkout, install the pinned
tools first:

```console
mise install
just preflight
```

## License

Apache-2.0 (see [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE); contributions
follow the inbound `Apache-2.0 OR MIT` clause in
[`CONTRIBUTING.md`](CONTRIBUTING.md)).
