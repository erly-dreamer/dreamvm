# DREAM Features

DREAM is a BEAM virtual machine written in safe Rust that runs Erlang, Elixir,
and Gleam applications and brings supervised actors, durable virtual actors,
and in-process script sandboxes directly to Rust. The project is pre-1.0
(`0.1.0-dev`) and is tested continuously against OTP 29.1.2. Check the
[BEAM compatibility matrix](reference/beam-compat-matrix.md) for per-module
coverage and [Known limitations](reference/known-limitations.md) before
deploying.

## Start from what you want to build

| Goal | Capability | Cargo profile / tool |
| --- | --- | --- |
| Give Rust workers isolated state and automatic restarts | [Supervised Rust Actors and Process Homes](#supervised-rust-actors-and-process-homes) | `actors` (optional `fiber`) |
| Manage keyed entities like accounts, carts, or device twins | [Durable Virtual Actors (Grains)](#durable-virtual-actors-grains) | `actors, grains` or `full` |
| Call between Rust and Elixir, Erlang, or Gleam | [Two-Way Rust, Elixir, Erlang, and Gleam Interop](#two-way-rust-elixir-erlang-and-gleam-interop) | `full` (or `beam-core`) |
| Run Phoenix apps and author typed LiveViews in Rust | [Phoenix and Typed Rust LiveViews](#phoenix-and-typed-rust-liveviews) | `full` + `dreamvm-liveview` |
| Evaluate tenant or plugin `.beam` rules with capability and resource limits | [Capability-Gated Script Sandboxes and Isolates](#capability-gated-script-sandboxes-and-isolates) | `beam-core` |
| Ship fast JIT or single-file AOT binaries | [Tiered JIT, Ahead-of-Time Native Binaries, and Fast Boot](#tiered-jit-ahead-of-time-native-binaries-and-fast-boot) | `full` / `dreamvm build` |
| Reload Elixir, Erlang, Gleam, and Rust live in one session | [Interactive Live Reload Across BEAM and Rust](#interactive-live-reload-across-beam-and-rust) | `dreamvm dev` / `dreamvm check` |
| Connect Rust, DREAM, and stock OTP nodes in a cluster | [Multi-Node Clustering over TCP, mTLS, and QUIC](#multi-node-clustering-over-tcp-mtls-and-quic) | `actors, cluster` or `full` |
| Catch multi-node races deterministically on one thread | [Deterministic Cluster Simulation and Differential Testing](#deterministic-cluster-simulation-and-differential-testing) | `dreamvm-test` / `dreamvm test --sim` |
| Debug across languages with replay, traces, and crashdumps | [Time-Travel Debugging, Stitched Stacktraces, and Live Observability](#time-travel-debugging-stitched-stacktraces-and-live-observability) | `full` / `dreamvm debug` |
| Parse `.beam`, ETF, crashdumps, or OTP types without the VM | [Standalone erly-* Crates (Use Without the VM)](#standalone-erly--crates-use-without-the-vm) | Standalone `erly-*` crates |

## Supervised Rust Actors and Process Homes

Cargo profile: `actors` (`default-features = false, features = ["actors"]`;
optional `"fiber"`).

Instead of wiring Tokio channels, retry loops, and shared mutexes by hand,
DREAM gives each stateful Rust worker a lightweight process identity (`Pid`), a
private message queue (`mailbox`), and a supervisor (`SupervisorSpec`) that
restarts it from clean state if it panics. `Vm` owns the runtime threads and
graceful shutdown, while `vm.node()` returns a cheap, cloneable `Node` handle
for spawning and calling actors across `Async` processes (futures polled by
DREAM's schedulers, with Tokio timers and I/O), bounded
`Thread` pools (blocking calls), and optional `Fiber` coroutines.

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

To restart a crashed worker from clean state, start it under a
`SupervisorSpec` as
[02-rust-supervised-workers](../examples/02-rust-supervised-workers/) does.

- **Examples:** [01-rust-rate-limiter](../examples/01-rust-rate-limiter/),
  [02-rust-supervised-workers](../examples/02-rust-supervised-workers/),
  [03-rust-process-homes](../examples/03-rust-process-homes/)
- **Guides:** [Getting started](guides/getting-started.md),
  [Coming from Rust](guides/coming-from-rust.md),
  [Process homes](guides/process-homes.md),
  [Supervision](guides/supervision.md)
- **Reference:** [Process homes contract](reference/rust-sdk/process-homes.md),
  [Lifecycle and cancellation](reference/rust-sdk/lifecycle.md)

## Durable Virtual Actors (Grains)

Cargo profiles: `actors, grains` (local Rust), `actors, cluster, grains`
(distributed Rust), or `full` (Rust, Elixir, and Erlang together).

Message stateful entities such as accounts, gift cards, device twins, or user
sessions directly by logical ID (for example `("ledger_grain", "acct-alice")`)
from Rust (`GrainSpec`), Elixir (`use DreamVM.Grain`), or Erlang
(`-behaviour(dreamvm_grain)`) without managing process registries or fighting
database row-lock contention. DREAM activates a grain on its first message and
recovers its state after a crash when durability is enabled. On `GrainOptions`,
you can opt into snapshot mode (persisting state checkpoints) or journal mode
(recording turn inputs and side-effect receipts via `effect` for deterministic
replay, alongside durable reminders and `upcast` schema migrations),
same-call-chain reentrancy (`ReentrancyPolicy::CallChain` for deadlock-free
`A -> B -> A` calls), and `idle_timeout` unloading when a grain goes quiet.

```rust,ignore
// Excerpt from examples/04-rust-durable-grains (LedgerGrain enables Journal,
// CallChain reentrancy, and idle_timeout on GrainOptions::single()):
let store = Arc::new(FsWalGrainStore::open("./var/grain-wal")?);
node.register_grain::<LedgerGrain>(store)?;

// Wakes "acct-alice" on first call and deduplicates retries by RequestId:
let alice = node.grain::<LedgerGrain>("acct-alice");
let reply = alice
    .call_with_id(RequestId(1001), LedgerCall::Deposit { cents: 10_000 })
    .await?;
assert_eq!(reply.balance_cents, 10_000);
```

- **Examples:** [04-rust-durable-grains](../examples/04-rust-durable-grains/),
  [08-elixir-durable-grains](../examples/08-elixir-durable-grains/),
  [11-distributed-cluster-and-grains](../examples/11-distributed-cluster-and-grains/)
- **Guides and concepts:** [Build durable virtual actors](guides/durable-grains.md),
  [Virtual actors concept](concepts/virtual-actors.md)
- **Reference:** [Grains SDK contract](reference/rust-sdk/grains.md)

## Two-Way Rust, Elixir, Erlang, and Gleam Interop

Cargo profile: `full` (default; `beam-core` for minimal embedded BIFs and
imports).

Call Erlang, Elixir, and Gleam functions from Rust with compile-time checked
signatures, call statically linked Rust code from BEAM where panics become
catchable process exceptions rather than C memory crashes, and let OTP
supervisors start and monitor stateful Rust services as ordinary PIDs. Both
sides exchange standard BEAM terms and `gen_server` messages. From BEAM, mark
Rust callbacks with `#[bif(typed)]` (paired with `[rust] companion_modules` in
`dreamvm.toml` and optional `schedule = "dirty_cpu"` off-scheduler execution),
compile and link Rustler 0.37.4 crates using supported APIs statically without
source changes (see the
[Rustler compatibility report](reference/rustler-compatibility-report.md)), or
spawn supervised Rust services via `register_service!` and
`DreamVM.Native.spawn_link/2,3` (`:dreamvm_native.spawn_link/2,3`). From Rust, `#[beam_module]` generates typed
wrappers around BEAM exports, `Resource<T>` shares reference-counted Rust state
safely, and `node.fun` or `node.fun_async` passes Rust closures into BEAM
higher-order functions.

```rust,no_run
use dreamvm::bif::bif;
use dreamvm::imports::beam_module;
use dreamvm::prelude::*;

// Rust -> BEAM: typed wrapper around Elixir's PricingRules.tax_cents/1
#[beam_module("Elixir.PricingRules")]
mod pricing_rules {
    #[import]
    pub fn tax_cents(subtotal_cents: u64) -> u64;
}

#[derive(Encode)]
pub enum DiscountError {
    InvalidBasisPoints,
}

// BEAM -> Rust: declared under `[rust] companion_modules = ["pricing_native"]`
#[bif(module = "pricing_native", typed)]
pub fn apply_discount(subtotal_cents: u64, bps: u16) -> Result<u64, DiscountError> {
    if bps > 10_000 {
        return Err(DiscountError::InvalidBasisPoints);
    }
    let discount = ((u128::from(subtotal_cents) * u128::from(bps)) / 10_000) as u64;
    Ok(subtotal_cents - discount)
}
```

```elixir
# Statically linked into the binary; called like any BEAM module (1_500 bps = 15%):
{:ok, 8500} = :pricing_native.apply_discount(10_000, 1_500)
```

- **Examples:** [06-rust-and-elixir-services](../examples/06-rust-and-elixir-services/),
  [07-rust-bifs-and-rustler-nifs](../examples/07-rust-bifs-and-rustler-nifs/),
  [09-gleam-and-rust-workers](../examples/09-gleam-and-rust-workers/)
- **Guides:** [Coming from BEAM](guides/coming-from-beam.md),
  [Calling Rust from BEAM](guides/calling-rust-from-beam.md),
  [Calling BEAM from Rust](guides/calling-beam-from-rust.md),
  [Migrating Rustler NIFs](guides/migrating-nifs.md),
  [Elixir with Rust](guides/elixir-with-rust.md),
  [Erlang with Rust](guides/erlang-with-rust.md),
  [Gleam with Rust](guides/gleam-with-rust.md)
- **Reference:** [Native functions contract](reference/rust-sdk/native-functions.md),
  [Imports contract](reference/rust-sdk/imports.md),
  [Rustler compatibility report](reference/rustler-compatibility-report.md)

## Phoenix and Typed Rust LiveViews

Cargo profile: `full` (plus `dreamvm-liveview` for Rust views).

DREAM runs unmodified Elixir Phoenix applications (HTTP/1, HTTP/2, TLS,
Channels, PubSub, Presence, and LiveView) and also lets teams implement
high-throughput views in Rust with `dreamvm-liveview` mounted through
`DreamVM.LiveView.Adapter`. Phoenix keeps ownership of the WebSocket process,
navigation, and wire diffing, while Rust `LiveView` callbacks decode declared
fields from socket assigns and render escaped HTML and SVG through compile-time
checked `heex!` and `heex_svg!` macros that catch missing fields or unsafe
attribute interpolation during `cargo build`. Async callbacks can await
services, `Phoenix.PubSub`, and other BEAM functions on the LiveView's own
process.

```rust,ignore
use dreamvm_liveview::prelude::*;

#[derive(Assigns)]
struct StatusAssigns { service: String, healthy: bool }
#[derive(LiveEvent)]
enum StatusEvent { ToggleHealth }
struct ServiceBadge;

impl LiveView for ServiceBadge {
    const NAME: &'static str = "service_badge";
    type Assigns = StatusAssigns;
    type Event = StatusEvent;
    type Info = StatusEvent;
    fn template() -> &'static Template<StatusAssigns> {
        heex!(StatusAssigns, "<button phx-click=\"toggle_health\">{@service}: {@healthy}</button>")
    }
    fn mount(_: Payload<'_>, _: Payload<'_>, _: Payload<'_>, ctx: &MountCtx<'_>) -> Result<ViewStep<StatusAssigns>, ViewError> {
        Ok(ctx.ready(StatusAssigns { service: "edge-api".into(), healthy: true }))
    }
    async fn handle_event(event: StatusEvent, mut a: StatusAssigns, _: &mut ViewCtx<'_>) -> Result<ViewReady<StatusAssigns>, LiveViewError> {
        match event {
            StatusEvent::ToggleHealth => {
                a.healthy = !a.healthy;
                Ok(ViewReady::new(a))
            }
        }
    }
}

register_live_view!(ServiceBadge);
```

- **Examples:** [10-phoenix-rust-liveview](../examples/10-phoenix-rust-liveview/),
  [acceptance/phoenix_app](../acceptance/phoenix_app/)
- **Guide:** [Phoenix and LiveView](guides/phoenix-liveview.md)
- **Reference:** [LiveView SDK contract](reference/rust-sdk/liveview.md),
  [Phoenix conformance](reference/conformance/phoenix.md)

## Capability-Gated Script Sandboxes and Isolates

Cargo profile: `beam-core` (`default-features = false, features = ["beam-core"]`;
runs synchronously on the calling Rust thread).

Evaluate tenant or plugin Erlang, Elixir, or DSL `.beam` rules directly on the
calling Rust thread while restricting capabilities and capping resource usage.
`ScriptSandbox` defaults to `SandboxSurface::PureScript` (blocking process
spawning, ETS, node inspection, and host file or network I/O), preempts
infinite loops at an exact reduction fuel budget, caps memory and new atoms per
sandbox, and records denied capability probes in an `AuditSink`. For
multi-process workloads, `VmIsolate` shares read-only prevalidated boot
snapshots across isolated VMs bounded by virtualized filesystem and network
policies alongside per-isolate fuel, memory, and process quotas. These
in-process sandboxes restrict capabilities and bound fuel and memory for tenant
or plugin BEAM rules; hostile workloads require an OS-sandboxed process,
container, or microVM boundary.

```rust,no_run
use dreamvm::prelude::*;
use dreamvm::sandbox::{SandboxSurface, ScriptEvalError, ScriptSandbox};

#[derive(Debug, Decode, PartialEq, Eq)]
#[term(tuple)]
struct PromoQuote {
    discount_cents: i64,
    total_cents: i64,
}

fn eval_tenant_rules(
    tenant_promo_beam: &[u8],
    rogue_tenant_beam: &[u8],
) -> Result<(), Box<dyn std::error::Error>> {
    let mut sandbox = ScriptSandbox::builder()
        .with_surface(SandboxSurface::PureScript)
        .with_beam_module(tenant_promo_beam)
        .with_beam_module(rogue_tenant_beam)
        .build()?;

    let quote: PromoQuote = sandbox.eval_call(
        "tenant_promo",
        "apply_promo",
        (12_000_i64, 3_i64, atom("vip")),
        20_000,
    )?;
    assert_eq!(quote, PromoQuote { discount_cents: 1_800, total_cents: 10_200 });

    let spin = sandbox.eval_call::<(i64,), i64>("rogue_tenant", "spin_forever", (0,), 2_000);
    assert!(matches!(spin, Err(ScriptEvalError::FuelExhausted { budget_reds: 2_000 })));
    Ok(())
}
```

- **Example:** [05-sandboxed-tenant-rules](../examples/05-sandboxed-tenant-rules/)
- **Guides and concepts:** [Run untrusted BEAM scripts in ScriptSandbox](guides/script-sandbox.md),
  [Trust and isolation boundaries](concepts/trust-and-isolation.md)
- **Reference:** [Sandbox and isolate contract](reference/rust-sdk/sandbox.md)

## Tiered JIT, Ahead-of-Time Native Binaries, and Fast Boot

Cargo profile: `full` / `dreamvm build` (`server`, `mobile-aot`, `beam-std`,
`native-processes`).

`dreamvm build` packages your BEAM bytecode, chosen runtime profile, and Rust
code from `dreamvm.toml` (Mix, Gleam, rebar3, or Cargo projects) into one
standalone executable (`build/<project.name>` by default) with fast startup,
Mix release support, and `/healthz` plus `/readyz` HTTP probes on
`dreamvm daemon`. At runtime DREAM compiles hot `.beam` functions with a tiered
Cranelift JIT by default, or compiles modules ahead of time into static machine
code (`--codegen aot`, `--codegen aot-only` omitting runtime code generation
for hosts that enforce write-xor-execute memory policies, or
`--codegen aot-closed`), with optional pre-warmed read-only boot snapshots
(`--snapshot`, stored in `.rodata`) and whole-program `.beam` dead-code
elimination (`--shake=modules|deep`).

```console
$ cd examples/13-single-binary-and-ops
$ dreamvm config check
$ dreamvm build --locked --codegen aot-closed --shake=deep --snapshot
$ ./build/ops_demo doctor --compat
$ ./build/ops_demo daemon --healthz-addr 0.0.0.0:9090
```

- **Examples:** [13-single-binary-and-ops](../examples/13-single-binary-and-ops/),
  [07-rust-bifs-and-rustler-nifs](../examples/07-rust-bifs-and-rustler-nifs/)
- **Guide:** [Application assembly](guides/assembly.md)
- **Reference:** [Operations deployment](reference/operations/deployment.md),
  [Configuration reference](reference/configuration.md),
  [CLI reference](reference/dreamvm-cli.md),
  [Mix releases](reference/operations/mix-releases.md)

## Interactive Live Reload Across BEAM and Rust

Workstation CLI: `dreamvm dev`, `dreamvm check`, and drop-in `erl`/`iex`/`mix`.

`dreamvm dev` runs on the workstation `dreamvm` CLI (while assembled
`dreamvm build` production binaries compile dynamic reload out) and watches
Elixir, Erlang, Gleam, LiveView templates, `config/*.exs`, dependencies,
Rustler NIFs, and `dreamvm` Rust services together in one persistent session.
Editing a `[rust]` leaf service, BIF, or LiveView crate recompiles a checked
generation in the background and reloads it in place inside the running VM,
keeping open TCP and WebSocket connections, ETS tables, and `iex` history
alive. `#[derive(ReloadableService)]` actors keep their live PID and state when their
struct layout is unchanged, or transform state across a layout change when the
service implements `migrate_state`. `#[derive(Resource)]` and Rustler resource
handles survive in place when their struct layout is unchanged, and mark
pre-existing handles stale (`stale_dev_resource`) if their struct layout
changes. Rebuilding a `RustOuter` host binary instead starts the new process
and hands listening sockets over via `take_or_bind_listener` while the old
process drains. Pair this with `dreamvm check` for unified config, Rust
boundary lints (`--lint`), and cross-module spec and behaviour checks
(`--specs`), plus `dreamvm link` for drop-in `erl`, `iex`, and `mix` launchers.

```console
$ dreamvm dev
$ dreamvm check
$ dreamvm check --lint --deny-lints crates/my_native_service
$ dreamvm iex -S mix
iex(1)> DreamVM.code_info()
```

- **Examples:** [06-rust-and-elixir-services](../examples/06-rust-and-elixir-services/),
  [10-phoenix-rust-liveview](../examples/10-phoenix-rust-liveview/)
- **Guide:** [Interactive development and hot reload](guides/dev-workflow-and-hot-reload.md)
- **Reference:** [CLI reference](reference/dreamvm-cli.md),
  [Dev reload contract](reference/rust-sdk/dev-reload.md),
  [Native Rust lints](reference/native-lints.md)

## Multi-Node Clustering over TCP, mTLS, and QUIC

Cargo profiles: `actors, cluster` (pure-Rust nodes) or `full` (mixed Rust,
BEAM, and stock OTP clusters; optional `"tls"` and `"quic"`).

DREAM speaks the standard Erlang distribution wire protocol, so pure-Rust
`actors, cluster` binaries, DREAM nodes, and stock Erlang/OTP nodes can join
the same cluster. Embedded or external EPMD resolves named peers' distribution
ports so nodes connect on demand when an operation targets a peer (while
`VmCluster::start` connects its configured members explicitly). Connections
authenticate over TCP, mutual TLS (pinning certificate identities to node
hostnames via `TlsVerifyMode`), or multi-stream QUIC (avoiding head-of-line
blocking), run unmodified OTP `pg`, `global`, and distributed `mnesia`, and
support `hub_tier` relay topologies when worker counts outgrow full-mesh socket
pairs.

```rust,ignore
// Excerpt from examples/11-distributed-cluster-and-grains:
let alpha = NodeName::parse("alpha@127.0.0.1")?;
let beta = NodeName::parse("beta@127.0.0.1")?;
let cluster = VmCluster::start(
    VmClusterConfig::new("cluster-cookie")
        .node(alpha.clone(), VmConfig::new())
        .node(beta.clone(), VmConfig::new()),
).await?;
assert_eq!(cluster.member(&alpha).unwrap().connected_nodes(), [beta]);
println!("epmd={}", cluster.epmd_addr());
tokio::signal::ctrl_c().await?;
```

```console
# In a second terminal while the cluster process is running, using the address printed above:
$ dreamvm cluster status alpha@127.0.0.1 --cookie cluster-cookie --epmd-address <printed-ip:port>
```

- **Examples:** [11-distributed-cluster-and-grains](../examples/11-distributed-cluster-and-grains/),
  [acceptance/phoenix_app](../acceptance/phoenix_app/)
- **Guide:** [Distributed clusters](guides/distributed-clusters.md)
- **Reference:** [Embedding distributed nodes](reference/rust-sdk/embedding.md),
  [CLI reference](reference/dreamvm-cli.md)

## Deterministic Cluster Simulation and Differential Testing

Companion crate: `dreamvm-test` (`[dev-dependencies]`) and `dreamvm test --sim`.

Multi-node timeouts, network splits, and disk-full errors are normally slow and
flaky to reproduce. `dreamvm test --sim` executes `[[test.sim]]` suites from
`dreamvm.toml` across 1 to 16 simulated cluster nodes deterministically on a
single OS thread: when all processes wait, the virtual clock advances directly
to the next scheduled timer or deadline without sleeping wall-clock
milliseconds (still evaluating due work across simulated nodes and schedulers),
`:dreamvm_sim` (`DreamVM.Sim`) injects asymmetric partitions and filesystem
faults from test code, and counterexample shrinking searches for a shorter
schedule that reproduces the failure (falling back to the original failing seed
and `.sim.cbor` trace if no shorter schedule reproduces). On the Rust side,
`dreamvm-test` provides `#[dreamvm_test::test]`, stateless `Vm`, stateful
`LiveVm`, `SimVm`, `SimCluster`, `TestCluster`, and live `OtpOracle` checks
against C BEAM.

```console
$ cd examples/12-deterministic-sim-and-chaos
$ dreamvm test --sim --seeds 50 --chaos net --module lease_sim_suite --function run_buggy_cluster --out-reproducer split_brain.sim.cbor
$ dreamvm test --sim --replay split_brain.sim.cbor
```

```erlang
ok = dreamvm_sim:partition([node_a@sim], [node_b@sim], #{asymmetric => true}),
ok = dreamvm_sim:advance_time(65000),
%% The jump applies at the next scheduler boundary, so wait one tick to reach it:
receive after 1 -> ok end,
ok = dreamvm_sim:heal_network().
```

- **Example:** [12-deterministic-sim-and-chaos](../examples/12-deterministic-sim-and-chaos/)
- **Guides:** [Deterministic simulation](guides/deterministic-simulation.md),
  [Test from Rust](guides/testing-from-rust.md),
  [Test from BEAM](guides/testing-from-beam.md)
- **Reference:** [BEAM compatibility matrix](reference/beam-compat-matrix.md)

## Time-Travel Debugging, Stitched Stacktraces, and Live Observability

Cargo profile: `full` / `dreamvm debug`, `dreamvm top`,
`dreamvm inspect crashdump`, `dreamvm mcp`.

Inspect live processes and exact per-actor Rust memory, render Rust service
state with redacted secrets, set editor breakpoints and step deterministically
inside an isolated simulation session, and replay or bisect captured multi-node
failures. DREAM organizes observability and debugging into three workflows:

- **Live, non-intrusive inspection:** `dreamvm top --node NODE` and
  `erly-inspect` query running nodes without pausing them, while
  `dreamvm inspect` reads `.beam` files, crash dumps, and the linked Rustler
  inventory offline. Every scheduler
  records recent context switches, sends, receives, and Rust boundary crossings
  in a lock-free `2 MiB` per-scheduler event ring, the allocation tracker
  attributes Rust heap bytes to each actor (`DreamVM.Native.info/0,1`), and
  `#[derive(Inspect)]` with `#[inspect(redact)]` renders structured Rust
  service fields with automatic secret redaction
  (`DreamVM.Native.inspect_state/1,2`). A tail-call history buffer, armed on
  demand or automatically after a qualifying supervisor crash and restart,
  preserves frames across tail-recursive loops, and an uncaught exception's
  stacktrace stitches Erlang, Elixir, Gleam, and Rust frames into one trace.
- **Editor breakpoints and stepping in simulation:** `dreamvm debug dap`
  launches or runs targets inside an isolated deterministic simulation session
  for IDE breakpoints, forward stepping, and reverse stepping.
- **Failure capture, deterministic replay, and bisection:** `dreamvm debug
  export` captures `.sim.cbor` incident bundles from crash dumps,
  `dreamvm debug replay --step-cause` and `dreamvm debug bisect` isolate
  regressions deterministically, `dreamvm inspect crashdump` queries CBOR or
  text crash dumps, and `dreamvm mcp` exposes a Model Context Protocol server
  (read-only by default, with explicit `--allow-mutating` opt-in) for bounded
  incident triage.

```console
$ dreamvm top --grains --node api@127.0.0.1 --cookie local-dev
$ dreamvm debug dap --listen 127.0.0.1:4711
$ dreamvm debug replay --pa _build/test/lib/lease_sim/ebin --step-cause split_brain.sim.cbor
$ dreamvm debug export --dump erl_crash.dump.cbor --pa _build/prod/lib/my_app/ebin --out incident.sim.cbor
$ dreamvm inspect crashdump query --tier summary erl_crash.dump.cbor
$ dreamvm mcp --stdio --dump erl_crash.dump.cbor
```

- **Example:** [13-single-binary-and-ops](../examples/13-single-binary-and-ops/)
- **Guides:** [Debugging across BEAM and Rust](guides/debugging.md),
  [Observability](guides/observability.md)
- **Reference:** [Observability SDK contract](reference/rust-sdk/observability.md),
  [Operator observability](reference/operations/observability.md),
  [Diagnostic runbook](reference/operations/diagnostics.md)

## Standalone erly-* Crates (Use Without the VM)

Standalone crates: `erly-symbols`, `erly-etf`, `erly-beam`, `erly-dist`,
`erly-epmd`, `erly-crashdump`, `erly-trace`, `erly-inspect`, `erly-release`,
`erly-storage`, `erly-syntax`, `erly-source`, `erly-types`, and
`erly-types-stdlib`.

DREAM's format parsers, wire state machines, crashdump and trace readers, and
set-theoretic type checker ship as 14 `#![forbid(unsafe_code)]` `Apache-2.0`
crates independent of the DREAM VM runtime. Thirteen of the 14 compile as pure
Rust in their default feature sets (`erly-source` compiles C tree-sitter
grammars for Erlang, Elixir, and Gleam, and `erly-dist`'s optional `tls` and
`quic` features pull in `ring`). Any Rust CLI, inspector, or stock BEAM tooling
project can depend on them directly to parse `.beam` files, decode ETF packets,
talk to EPMD or Erlang distribution, or inspect `erl_crash.dump` files without
embedding a virtual machine.

- **Example:** [14-standalone-erly-inspector](../examples/14-standalone-erly-inspector/)
- **Guide:** [Standalone `erly-*` crates](guides/standalone-erly-crates.md)
- **Reference:** [Rust SDK overview](reference/rust-sdk/README.md)

## When Another Approach Is Simpler

- **Plain Tokio tasks and channels:** if your Rust application only needs async
  I/O, request-scoped tasks, and ordinary `Result` error propagation without
  supervision trees, remote mailboxes, or BEAM interop, standard Tokio has
  fewer concepts to manage.
- **Stock Erlang/OTP:** if you run a pure Erlang or Elixir application that
  relies on dynamically loaded third-party C `.so` NIF libraries, stock OTP
  supports dynamic shared libraries natively.
- **OS processes, containers, or microVMs:** if you must execute hostile native
  machine code or defend against hardware side channels, isolate workloads at
  the OS or virtualization boundary rather than inside a shared process.

See the [project README](../README.md) and
[Known limitations](reference/known-limitations.md) for current platform and
runtime boundaries.
