# Rust and BEAM interoperability

DREAM can host Rust processes alongside Erlang and Elixir processes. Both sides
use ordinary BEAM terms, pids, mailboxes, links, monitors, and supervision.
Rust authors work through the `dreamvm-native` facade rather than depending on
the VM's implementation crates directly.

This directory currently contains maintainer design references for the v0.8
interop work. Some pages describe target behavior that is still being built.
For exact current behavior, prefer the public Rust API, executable tests, and
the generated surface inventory.

The durable design commitments are small:

- Rust and BEAM code use ordinary BEAM protocols on the wire.
- Rust authors get typed APIs at compile time rather than bridge objects at
  runtime.
- Capabilities such as sending, spawning, and evaluation are passed explicitly;
  native code does not gain ambient VM authority.
- Costs and suspension points should be visible in API types and method names.

## Current entry points

- The [native counter example](../../examples/native-counter/) is the smallest
  complete typed service and is executed by `just gate`.
- The [native supervision example](../../examples/native-supervision/) shows a
  Rust-authored supervisor replace a failed async worker behind one registered
  name, with no OTP runtime payload.
- The [interop testing example](../../examples/interop-testing/) compiles a
  small Erlang client in a live VM, calls its real typed Rust service, and
  shows the committed-fixture and oracle-replay path for larger tests.
- The [process homes example](../../examples/process-homes/) runs one job across
  fiber, async-task, and bounded-thread processes using only the public SDK.
- The [supervised counter example](../../examples/supervised-counter/) assembles
  a Mix application whose Elixir supervisor restarts a crashed Rust service.
- [`dreamvm-native`](../../crates/dreamvm-native/src/lib.rs) is the
  one-dependency Rust SDK. Its crate and module rustdoc own the public API
  contract.
- [16-surface-inventory.md](16-surface-inventory.md) lists every SDK export and
  BEAM-visible interop function. `cargo xtask surface-inventory` generates and
  verifies it.
- [`tests/external-consumers/`](../../tests/external-consumers/) verifies the
  facade from projects outside the workspace dependency graph.
- [`dreamvm-host-runtime` tests](../../crates/dreamvm-host-runtime/tests/)
  exercise embedding, typed calls, process homes, imports, and supervision
  against a running VM.
- [`dreamvm-acceptance` tests](../../crates/dreamvm-acceptance/tests/) cover the
  mixed Rust and BEAM application seams that have acceptance tests today.

## Design references

- [01-tiers.md](01-tiers.md): where Rust code runs and how to choose a process
  home.
- [02-terms-and-codec.md](02-terms-and-codec.md): term encoding, decoding,
  borrowing, and ownership.
- [03-env-and-suspend.md](03-env-and-suspend.md): native call context,
  suspension, and the borrow rules around it.
- [04-messaging.md](04-messaging.md): typed requests, deliveries, replies, and
  selective receive.
- [05-lifecycle.md](05-lifecycle.md): boundary errors, BEAM exceptions,
  process exits, panic containment, cancellation, and supervision behavior.
- [06-imports.md](06-imports.md): calling Erlang and Elixir from Rust.
- [07-assembly.md](07-assembly.md): linking native crates into a DREAM binary.
- [08-observability.md](08-observability.md): process and runtime
  introspection.
- [09-acceptance.md](09-acceptance.md): intended end-to-end release coverage.
- [11-coming-from-rust.md](11-coming-from-rust.md): concepts and choices for
  Rust developers.
- [12-coming-from-erlang.md](12-coming-from-erlang.md): concepts and choices
  for Erlang and Elixir developers.
- [13-lints.md](13-lints.md): interop-specific static checks.
- [14-embedding.md](14-embedding.md): running DREAM inside a Rust program.
- [15-performance.md](15-performance.md): choosing a boundary and measuring its
  cost in an application workload.

These documents are being reduced from implementation plans into current
architecture and task guides. Verify a design claim against the tree before
using it as an implementation fact.

## Naming

User-facing commands, modules, and packages use `dreamvm`. The project and VM
are called DREAM in prose. Existing `dream.toml` configuration filenames keep
their shipped spelling.
