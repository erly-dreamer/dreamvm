# Rust and BEAM interoperability

DREAM lets Rust and BEAM code share pids, mailboxes, links, monitors, and
supervision in one executable. Rust application code uses the `dreamvm-native`
SDK. Erlang, Elixir, and Gleam code sees ordinary BEAM terms and protocols.

## Start with a working example

From a DREAM source checkout, run the smallest typed Rust service:

```console
cargo run --manifest-path examples/native-counter/Cargo.toml
```

The example selects the `native-processes` feature, so it boots a live process
runtime without linking the BEAM bytecode engine. Once `dreamvm` is
[installed](../install.md), `dreamvm new --native PATH` creates a standalone
project with the same capability and a live-VM test.

Choose the example closest to the application you are building:

- [Native counter](../../examples/native-counter/) is the smallest typed Rust
  service hosted by a native-only DREAM runtime.
- [Tokio host](../../examples/tokio-host/) lends an existing runtime to DREAM,
  awaits a typed call, and performs graceful shutdown off the async workers.
- [Native supervision](../../examples/native-supervision/) restarts a failed
  async Rust worker behind one registered name.
- [Process homes](../../examples/process-homes/) uses the Rust-only
  `native-processes` feature and demonstrates async tasks, bounded OS threads,
  and scheduler fibers.
- [Embedded rules](../../examples/embedded-rules/) compiles and packages an
  Erlang application during the Rust build, then uses a generated typed import
  to call a module which calls a typed Rust service in the same VM.
- [Embedded Elixir](../../examples/embedded-elixir/) boots Elixir from a Rust
  application, reloads a module, and calls a typed Rust service with both
  DREAM-owned and host-lent Tokio runtimes.
- [Native extension](../../examples/native-extension/) defines BEAM-callable
  Rust functions, keeps shared state in a resource, and reads live OTP
  application configuration.
- [Interop testing](../../examples/interop-testing/) tests an Erlang caller and
  a typed Rust service in one live VM.
- [Erlang interop](../../examples/erlang-interop/) assembles a rebar3
  application and typed Rust service behind an ordinary `gen_server` protocol.
- [Supervised counter](../../examples/supervised-counter/) assembles an Elixir
  application whose OTP supervisor owns a Rust service.
- [Gleam interop](../../examples/gleam-interop/) assembles a Gleam module and a
  typed Rust service that share an ordinary `gen_server` protocol.

The examples use public APIs and are exercised by the repository checks.
DREAM's crates are not published to crates.io yet. Standalone Rust examples
use paths into this source tree; assembled examples use the exact SDK version
carried in the distribution executable's source bundle.

## Choose the SDK feature set

`dreamvm-native` has two additive feature levels:

| Feature selection | Includes | Choose it when |
| --- | --- | --- |
| Default features (`beam`) | Native processes plus BEAM loading, execution, BIF authoring, imports, and runtime bundles | The application runs Erlang, Elixir, or Gleam code |
| `default-features = false, features = ["native-processes"]` | Native pids, mailboxes, links, monitors, supervision, and all three Rust process homes | The application only needs DREAM's Rust process model |

The `beam` feature includes `native-processes`. Normal Cargo feature unification
therefore remains additive if another dependency requests the full VM.

## Follow a task guide

- [Coming from Rust](11-coming-from-rust.md) introduces the SDK, typed
  protocols, process homes, and the Rust-only build.
- [Coming from Erlang or Elixir](12-coming-from-erlang.md) shows how a native
  service fits into BEAM protocols, tests, and supervision trees.
- [Embedding DREAM](14-embedding.md) covers VM ownership, runtime contents,
  Tokio integration, multiple local VMs, and shutdown. The checked
  [embedded Elixir](../../examples/embedded-elixir/) and
  [Tokio-host](../../examples/tokio-host/) examples provide the BEAM-capable
  and Rust-only async application paths.
- [Building a mixed application](07-assembly.md) covers `dreamvm build`, native
  crates, Mix/rebar3/Gleam projects, runtime profiles, and application startup.
- [Terms and codecs](02-terms-and-codec.md), [messaging](04-messaging.md), and
  [failures and cancellation](05-lifecycle.md) describe the main protocol
  contracts.
- [Rust process recipes](cookbook.md) collects mailbox stashing, queued-message
  drains, detached replies, and supervision patterns.
- [Calling BEAM from Rust](06-imports.md) covers typed imports.
- [Testing](../../examples/interop-testing/) uses `dreamvm-test` for a live
  Rust-and-Erlang protocol test, then shows the committed fixture and OTP oracle
  path for compatibility work.

Before choosing a hot boundary, read
[Performance at the Rust and BEAM boundary](15-performance.md) and measure the
application's real message shapes. Current user-visible constraints are kept
in [Known limitations](../known-limitations.md).

## Reference material

- [Process homes](01-tiers.md)
- [Native call context and suspension](03-env-and-suspend.md)
- [Observability](08-observability.md)
- [Interop lints](13-lints.md)
- [SDK surface inventory](16-surface-inventory.md)

The generated surface inventory is useful when checking whether a type or
macro is part of the public SDK. The crate rustdoc remains the authority for an
individual item's current signature and error behavior.
