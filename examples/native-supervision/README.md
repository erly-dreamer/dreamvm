# Restart a failed Rust worker

**Why this matters.** Supervision is the pattern that makes Erlang systems
famous for reliability: instead of trying to handle every possible error inside
your code, you let a failing process crash and have a supervisor automatically
restart it. The supervisor enforces rules (how many restarts are allowed in a
time window, how long a child gets to shut down gracefully, and whether to
restart on normal exit or only on failure). This means your application
recovers from transient bugs, resource exhaustion, and unexpected states
without human intervention, while bounding the damage if something is truly
broken. This example shows those guarantees working in pure Rust.

## File Map

| File | Role | What it contains |
| --- | --- | --- |
| [`src/main.rs`](src/main.rs) | **DREAM / Domain Code & Entrypoint** | Typed worker protocol, `SupervisorSpec` configuration, restart walkthrough, and unit test |
| [`Cargo.toml`](Cargo.toml) | **Build Scaffolding** | Dependency manifest enabling `dreamvm`'s `actors` profile |

This example runs a supervised Rust worker in an embedded DREAM VM. The first
worker is added to a running Rust-authored supervisor, handles one request, and
exits with a failure reason. The supervisor starts a replacement, and the next
call reaches it through the same registered name. The example then terminates
the replacement and deletes its retained child specification.

Run it from the DREAM repository root:

```console
cargo run --manifest-path examples/native-supervision/Cargo.toml
```

Expected output:

```text
first worker: 42 (generation 1)
after restart: 22 (generation 2)
shutdown: Drained
```

The behavior is also an automated test:

```console
cargo test --manifest-path examples/native-supervision/Cargo.toml
```

## Why use DREAM here?

Tokio runs the worker's async Rust code. A plain Tokio task is enough when the
application only needs to await that task or inspect its `JoinHandle`. DREAM is
useful here because the worker also needs process policy: a stable address,
typed mailbox protocol, failure reason, dynamic child lifecycle, restart
strategy, restart intensity, and bounded shutdown. Those rules use the same
process model when an Erlang, Elixir, or Gleam process joins the application
later. The worker's `Shutdown::Timeout(Duration::from_secs(5))` keeps the unit
explicit while matching OTP's finite grace-period behavior.

The example uses the SDK's Rust-only process capability:

```toml
dreamvm = {
  path = "../../crates/dreamvm",
  default-features = false,
  features = ["actors"]
}
```

This keeps pids, mailboxes, links, monitors, registered names, supervision,
and Rust process homes. It omits BEAM bytecode loading and execution, BIF
implementations, ETS, ports, and distribution. `VmConfig::new()` therefore
starts the native process kernel without an OTP bundle or filesystem code
path, and the example needs no Erlang or Elixir installation.

Use the default `dreamvm` features instead when the application loads
Erlang, Elixir, or Gleam code. [Coming from Rust](../../docs/guides/coming-from-rust.md)
explains both feature sets and the available process APIs.
