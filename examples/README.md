# DREAM examples

Pick a project to run a supervised worker, call across languages, or try a
failure and watch the application recover. Each project includes its source,
tests, and a guide to the files you'll change.

From a DREAM checkout, run these commands to try the Rust rate limiter.
Use the same commands inside another example's directory to run that project.
The [installation guide](../docs/guides/start/01-install.md) covers the CLI
and build tools. Mixed projects also need the toolchains for their source languages.

```sh
cd examples/01-rust-rate-limiter
dreamvm run
dreamvm test
```

The limiter spends one workspace's tokens until a request has to wait.
A second workspace still has credits because its balance belongs to another
process. The tests exercise that behavior with the same worker implementation.

| Project | Languages | What to try | Guide |
| --- | --- | --- | --- |
| [01 Rate limiter](01-rust-rate-limiter/README.md) | `Rust` | Spend a workspace's tokens with calls and replenish them with a cast. | [Your first actor](../docs/guides/actors/01-why-processes-and-first-actor.md) |
| [02 Supervised workers](02-rust-supervised-workers/README.md) | `Rust` | Crash a webhook worker and reach its replacement by name. | [Supervision and failure](../docs/guides/actors/03-supervision-and-failure.md) |
| [03 Process homes](03-rust-process-homes/README.md) | `Rust` | Download and hash a document using async, thread, and fiber workers. | [Process homes](../docs/guides/actors/04-process-homes.md) |
| [04 Durable payment ledger](04-rust-durable-grains/README.md) | `Rust` | Transfer funds, evict the recipient, and recover the original receipt. | [Passivation, effects, and reminders](../docs/guides/grains/03-passivation-effects-and-reminders.md) |
| [05 Sandboxed tenant rules](05-sandboxed-tenant-rules/README.md) | `Rust` `Erlang` | Evaluate a discount and stop a looping rule when its budget runs out. | [Evaluate a one-off rule](../docs/guides/sandboxing.md#evaluate-a-one-off-rule-with-scriptsandbox) |
| [06 Inventory and checkout](06-rust-and-elixir-services/README.md) | `Rust` `Elixir` | Reserve stock from a Rust service supervised by the Elixir application. | [Elixir with Rust](../docs/guides/polyglot/04-elixir-with-rust.md) |
| [07 Rust BIFs and Rustler NIFs](07-rust-bifs-and-rustler-nifs/README.md) | `Elixir` `Rust` | Verify a webhook signature with a Rust built-in function and a Rustler extension. | [Migrate a Rustler NIF](../docs/guides/polyglot/07-migrating-rustler-nifs.md) |
| [08 Durable gift cards](08-elixir-durable-grains/README.md) | `Elixir` | Retry a top-up and restore a gift card after passivation. | [Elixir and Erlang grains](../docs/guides/grains/05-elixir-and-erlang-grains.md) |
| [09 Search workers](09-gleam-and-rust-workers/README.md) | `Gleam` `Rust` `Erlang` | Send a query from Gleam to a supervised Rust scorer through an Erlang adapter. | [Erlang and Gleam with Rust](../docs/guides/polyglot/05-erlang-and-gleam-with-rust.md) |
| [10 Multi-tenant isolates](10-multi-tenant-isolates/README.md) | `Rust` `Erlang` | Resume a tenant's calculation and send the result to another tenant with a smaller memory budget. | [Keep tenant workers in an isolate](../docs/guides/sandboxing.md#keep-tenant-workers-in-vmisolate) |
| [11 Distributed wallets](11-distributed-cluster-and-grains/README.md) | `Rust` | Move a wallet between nodes and retry a spend without charging twice. | [Clustered grains and migration](../docs/guides/distribution/03-clustered-grains-and-migration.md) |
| [12 Deterministic simulation and chaos](12-deterministic-sim-and-chaos/README.md) | `Erlang` `Rust` | Split the network during a job lease and replay a failing schedule. | [Chaos and shrinking](../docs/guides/testing-and-sim/03-chaos-and-shrinking.md) |
| [13 Single binary and operations](13-single-binary-and-ops/README.md) | `Elixir` `Rust` | Package a token service, start its daemon, and check readiness. | [Production daemons and releases](../docs/guides/build-and-ops/03-production-daemons-and-releases.md) |
| [14 Standalone inspector](14-standalone-erly-inspector/README.md) | `Rust` | Read a compiled module's exports and compare its audit report with an Erlang fixture. | [Standalone erly crates](../docs/guides/standalone-erly-crates.md) |

## Phoenix LiveView

The [Phoenix application with Rust views](https://github.com/erly-dreamer/dreamvm-liveview/tree/main/examples/phoenix-rust-liveview)
lives with the LiveView SDK. Follow its [LiveView guide](https://github.com/erly-dreamer/dreamvm-liveview/blob/main/docs/guides/liveview/README.md)
to mount a Rust view in your own Phoenix project.
