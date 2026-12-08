# DREAM guides

Start a supervised Rust process or call a Rust function from Erlang, Elixir,
or Gleam. Once you have a project running, choose the chapter sequence that
matches what you need it to do next.

| Guide | What you'll do |
| --- | --- |
| [Start with DREAM](start/README.md) | Install the tools, then run a Rust worker or a BEAM test that calls Rust. |
| [Actors](actors/README.md) | Send a request to a named process, defer its reply, and recover when a worker fails. |
| [Combine Rust and BEAM](polyglot/README.md) | Export functions, supervise Rust services from BEAM, and reload mixed projects during development. |
| [Durable grains](grains/README.md) | Address a worker by key, put its state on disk, and recover it after a restart. |
| [Distribution](distribution/README.md) | Connect to a peer, secure the connection, and move a stateful worker between nodes. |
| [Testing and simulation](testing-and-sim/README.md) | Compare a result with stock Erlang/OTP, advance virtual time, and replay a failing schedule. |
| [Observability and debugging](observability-and-debugging/README.md) | Inspect a mailbox, profile a slow request, or step back through a recorded failure. |
| [Build and operations](build-and-ops/README.md) | Assemble a single executable, measure boot snapshots, and check readiness during deployment. |

## Other ways to use DREAM

- [Sandboxing](sandboxing.md) shows how a Rust host can run one BEAM rule
  with a work limit or keep a separate VM for each tenant.
- [Standalone erly crates](standalone-erly-crates.md) read compiled modules
  and serialized terms from Rust without linking the VM.
- The [cookbook](cookbook/README.md) has recipes for HTTP handlers, busy
  mailboxes, storage adapters, and CI jobs.
- The [Rust LiveView guide](https://github.com/erly-dreamer/dreamvm-liveview/blob/main/docs/guides/liveview/README.md)
  shows how to mount Rust views in Phoenix and handle browser events.
