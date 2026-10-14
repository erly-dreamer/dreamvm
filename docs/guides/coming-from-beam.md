# Coming from Erlang or Elixir

DREAM runs compiled BEAM code under a Rust VM. The selected runtime supports
Erlang and Elixir application execution, code loading, distribution, and
Phoenix's BEAM-side stack. It also gives Rust applications typed ways to call
BEAM functions. BEAM callers can start runtime-installed compiled Rust service
factories; see [Use Erlang and Rust](erlang-with-rust.md). Link application Rust functions with `#[bif]` or the supported Rustler shim;
see [Call Rust from BEAM code](calling-rust-from-beam.md).

## What stays familiar

Your `.beam` modules, OTP applications, process messages, supervisors, and
`GenServer.call` protocol remain BEAM concepts. DREAM must match the pinned
C BEAM on the same loaded bytecode and input. The
[compatibility matrix](../reference/beam-compat-matrix.md) records checked
behavior and gaps.

For an application you already have, package its Mix or rebar3 project with
`dreamvm build`. [Application assembly](assembly.md) covers the manifest and
lock. The [Phoenix application](../../acceptance/phoenix_app/) is a checked
BEAM-only example with HTTP, LiveView wire behavior, Channels, PubSub,
Presence, and distribution.

## Add Rust on the current boundary

A Rust application can embed DREAM and call Erlang or Elixir code through
typed imports or eval. Start with [Calling BEAM](../../examples/calling-beam/)
and [Embedded Elixir](../../examples/embedded-elixir/). Rust-only work that
needs pids, mailboxes, links, monitors, or supervision can use
`dreamvm-native` with the `native-processes` feature; see the
[native counter](../../examples/native-counter/) and
[native supervision](../../examples/native-supervision/).

`#[bif]` and the supported Rustler shim make linked lexical Rust functions
callable from BEAM with selected codecs and exact resource ownership.
General process-aware callback reentry remains unfinished. The
[native function guide](native-functions.md) describes the available boundary
and current test evidence. The [ported-NIF directory](../../examples/ported-nif/)
is an OTP oracle for a future selected port.

## Test compatibility

Keep a real `.beam` fixture and the same inputs for DREAM and the
`mise.toml` pinned OTP. Compare return terms, exceptions, mailbox ordering,
and external effects. [Test from BEAM](testing-from-beam.md) and
[Acceptance testing](acceptance-testing.md) show the two levels of this
workflow.

The former Erlang interop and supervised counter examples used the retired
owning-term native callback path. Their source remains in Git history.
