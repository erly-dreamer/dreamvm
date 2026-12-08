# DREAM Examples

Each directory in `examples/` is a self-contained, runnable
project written for someone evaluating or learning DREAM from scratch. Every
example includes a `dreamvm.toml` manifest, so you can `cd` into any directory
and run `dreamvm run` and `dreamvm test` without setting environment variables
or running external databases.

Commands assume the toolchains from `mise install` are active in your shell. If
you do not activate `mise` globally, prefix each command with `mise exec --`.

## How Every Example Is Organized

Every example `README.md` includes at least two required sections:

- **File Map:** Files in recommended reading order, separating **DREAM domain
  code** from commented **host, web, cluster, and build support** files.
- **Run and Test:** Zero-argument `dreamvm run` and `dreamvm test` commands,
  plus an optional `### Try It Live` section with interactive commands such as
  `dreamvm dev`, `dreamvm test --sim`, `dreamvm build`, and `dreamvm top`.

Most examples also include introductory prose, new concepts, and a
step-by-step walkthrough.

## Where Should You Start?

- **Rust developer new to BEAM (actors, supervision, and Tokio integration):**
  Start at [`01-rust-rate-limiter`](01-rust-rate-limiter/README.md), continue to
  [`02-rust-supervised-workers`](02-rust-supervised-workers/README.md), and read
  [`03-rust-process-homes`](03-rust-process-homes/README.md) for mixing async
  I/O, blocking threads, and sequential fibers.
- **Elixir developer adding Rust or adopting DREAM:**
  Start at [`08-elixir-durable-grains`](08-elixir-durable-grains/README.md)
  (Elixir `use DreamVM.Grain`), then read
  [`07-rust-bifs-and-rustler-nifs`](07-rust-bifs-and-rustler-nifs/README.md) to
  port an existing Rustler NIF or write `#[bif(typed)]` functions, and
  [`06-rust-and-elixir-services`](06-rust-and-elixir-services/README.md) for a
  Rust program embedding a Mix project with `dreamvm dev` live reload.
- **Erlang / OTP developer:**
  Start at [`12-deterministic-sim-and-chaos`](12-deterministic-sim-and-chaos/README.md)
  (`rebar3` Erlang tested under deterministic simulation), read
  [`05-sandboxed-tenant-rules`](05-sandboxed-tenant-rules/README.md) for
  sandboxed `.erl` rule evaluation, and see `-behaviour(dreamvm_grain)` in the
  [durable grains guide](../docs/guides/durable-grains.md).
- **Gleam developer:**
  Start at [`09-gleam-and-rust-workers`](09-gleam-and-rust-workers/README.md) to
  supervise and call a typed `#[term(tuple)]` Rust service from Gleam.
- **Stateful virtual actors ("grains") and multi-node clusters:**
  Read [`04-rust-durable-grains`](04-rust-durable-grains/README.md) (Rust) or
  [`08-elixir-durable-grains`](08-elixir-durable-grains/README.md) (Elixir) on a
  single node first, then step up to the 3-node cluster in
  [`11-distributed-cluster-and-grains`](11-distributed-cluster-and-grains/README.md).
- **Sandboxed tenant plugins, single-binary ops, or standalone `erly-*` crates:**
  Read [`05-sandboxed-tenant-rules`](05-sandboxed-tenant-rules/README.md) for
  synchronous `ScriptSandbox` and
  [`10-multi-tenant-isolates`](10-multi-tenant-isolates/README.md) for
  resumable calls and ETF messages across `VmIsolate` tenants. Read
  [`13-single-binary-and-ops`](13-single-binary-and-ops/README.md)
  for `dreamvm build` (`build/ops_demo`), `dreamvm top`, and
  `dreamvm inspect crashdump`, and
  [`14-standalone-erly-inspector`](14-standalone-erly-inspector/README.md) for
  parsing `.beam` and ETF bytes in pure Rust without linking the VM.

## Examples at a Glance

| Example | Track and Profile | What You Will Build and Learn | Commands |
| :--- | :--- | :--- | :--- |
| [`01-rust-rate-limiter`](01-rust-rate-limiter/README.md) | Track 1: Pure Rust (`actors` + Tokio) | Per-workspace token-bucket `TypedGenServer`: calls, casts, `ServiceSpec::typed`, and lending the host Tokio runtime | `dreamvm run` / `dreamvm test` |
| [`02-rust-supervised-workers`](02-rust-supervised-workers/README.md) | Track 1: Pure Rust (`actors`) | Supervised webhook dispatcher: a stable registered name across crashes, `Transient` restart intensity, and dynamic children | `dreamvm run` / `dreamvm test` |
| [`03-rust-process-homes`](03-rust-process-homes/README.md) | Track 1: Pure Rust (`actors, fiber`) | Document ingestion across `Async` I/O, bounded `Thread` hashing (`thread_ceiling(1)`), and `Fiber` orchestration (`trap_exit`) | `dreamvm run` / `dreamvm test` |
| [`04-rust-durable-grains`](04-rust-durable-grains/README.md) | Track 1: Pure Rust (`actors, grains`) | Payment ledger `GrainSpec` on `FsWalGrainStore`: `RequestId` dedup, `CallChain` transfers, recorded effect replay, reminders, and `upcast` | `dreamvm run` / `dreamvm test` |
| [`05-sandboxed-tenant-rules`](05-sandboxed-tenant-rules/README.md) | Track 2: Sandbox (`beam-core`) | Synchronous promo rules in `ScriptSandbox` (`PureScript`): an `ErlangApp` `build.rs`, reduction budgets, a memory quota, blocked BIFs, and `with_audit_sink` | `dreamvm run` / `dreamvm test` |
| [`06-rust-and-elixir-services`](06-rust-and-elixir-services/README.md) | Track 3: Polyglot (Rust embedding Mix) | `VmConfig::from_project()` embedding `beam/`: `DreamVM.Native.spawn_link`, `#[beam_module]`, a shared catalog resource, `inspect_state`, and `dreamvm dev` | `dreamvm run` / `dreamvm test` / `dreamvm dev` |
| [`07-rust-bifs-and-rustler-nifs`](07-rust-bifs-and-rustler-nifs/README.md) | Track 3: Polyglot (Mix + Rust BIFs + Rustler) | Webhook HMAC verification comparing `#[bif(typed)]` (`dirty_cpu`) side by side with an unchanged statically linked `#[rustler::nif]` crate | `dreamvm run` / `dreamvm test` |
| [`08-elixir-durable-grains`](08-elixir-durable-grains/README.md) | Track 3: Elixir (`use DreamVM.Grain`) | Store gift card grains with `storage_dir`: lazy wake, retry dedup, recorded receipt replay, card-to-card transfers, and passivation | `dreamvm run` / `dreamvm test` |
| [`09-gleam-and-rust-workers`](09-gleam-and-rust-workers/README.md) | Track 3: Polyglot (Gleam + Rust) | Typed Gleam search app supervising a `#[term(tuple)]` Rust BM25 scorer through `dreamvm_native` with clean OTP shutdown | `dreamvm run` / `dreamvm test` |
| [`10-multi-tenant-isolates`](10-multi-tenant-isolates/README.md) | Track 2: Sandbox (`beam-core`) | Two `VmIsolate` tenants with independent memory and fuel caps, deterministic resumption, and an ETF bridge to a BEAM mailbox | `dreamvm run` / `dreamvm test` |
| [`11-distributed-cluster-and-grains`](11-distributed-cluster-and-grains/README.md) | Track 4: Cluster (`actors, cluster, grains`) | 3-node pure-Rust `VmCluster`: per-member `NamedVm::enable_cluster_grains`, `migrate_to`, `Consistency` quorum, and branch merge after a heal | `dreamvm run` / `dreamvm test` |
| [`12-deterministic-sim-and-chaos`](12-deterministic-sim-and-chaos/README.md) | Track 4: Simulation (`[[test.sim]]`) | `rebar3` distributed job leases under `net,vfs` chaos: virtual-time jumps, fault shrinking, `.sim.cbor` reproducers, and `--replay` | `dreamvm run` / `dreamvm test` / `dreamvm test --sim` |
| [`13-single-binary-and-ops`](13-single-binary-and-ops/README.md) | Track 4: Ops (`dreamvm build` + `dreamvm top`) | Packaging Elixir + Rust into `build/ops_demo` (`aot-only`) plus `dreamvm top` and `dreamvm inspect crashdump` | `dreamvm run` / `dreamvm test` / `dreamvm build` |
| [`14-standalone-erly-inspector`](14-standalone-erly-inspector/README.md) | Track 5: Standalone (`erly-beam` + `erly-etf`) | Pure-Rust tool parsing `.beam` chunks, MD5 digests, and ETF payloads without linking the DREAM VM | `dreamvm run` / `dreamvm test` |

Run each command from inside the example directory, for example
`cd examples/01-rust-rate-limiter`.

## Related Projects

- The [Rust LiveView example](https://github.com/erly-dreamer/dreamvm-liveview/tree/main/examples/phoenix-rust-liveview) shows typed Phoenix views with
  `dreamvm-liveview = "0.1"`.
- The [Phoenix acceptance application](../acceptance/phoenix_app/README.md)
  exercises BEAM-only Phoenix LiveView, Channels, PubSub, Presence, TLS, and
  LiveDashboard.
- The [Rustler NIF oracle](../acceptance/rustler_oracle/README.md) runs a stock
  OTP Rustler conformance suite against DREAM.
