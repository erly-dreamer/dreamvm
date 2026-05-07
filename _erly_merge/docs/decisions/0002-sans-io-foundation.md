# 0002: Sans-io for protocol crates

Status: Accepted
Date: 2026-05-07

## Context

`rizer` will host protocol crates: at minimum the Erlang
distribution protocol (`rizer-erldist`), EPMD client
(`rizer-epmd`), and RPC layer (`rizer-rpc`). Future protocol
crates (trace event subscriptions, observer data, mnesia client,
release upgrades) are likely.

A protocol crate has two natural shapes:

- **I/O-driven.** The crate owns sockets, picks a runtime
  (`tokio`, `async-std`, blocking threads). Easy to use but ties
  every consumer to that runtime choice.
- **Sans-io.** The crate is a state machine that consumes "got
  bytes" events and produces "send bytes" / "deliver event"
  effects. It owns no I/O. Sync and async runners are thin
  adapter crates.

The Rust networking ecosystem has converged on sans-io for
well-specified protocols (`quinn` for QUIC, `h2` for HTTP/2,
`rustls` for TLS, `s2n-quic` etc.). The pattern is mature and
well-understood.

The sister project `diarizer` bans `tokio` and `async-std`
outright because diarizer never opens a socket. That ban does not
transfer to `rizer`, which fundamentally lives on the wire.

## Decision

Protocol crates are sans-io. They expose state machines that:

- Take input as `&[u8]` chunks ("bytes received") plus typed
  commands ("send this RPC", "close").
- Produce output as buffer-write requests ("send these bytes")
  plus typed events ("got reply", "peer disconnected").
- Own no sockets, no timers, and no runtime.

I/O drivers live in adapter crates: `rizer-erldist-blocking`,
`rizer-erldist-tokio`, etc. Foundation and protocol crates have
no `tokio` / `async-std` / `mio` / `socket2` dependencies.

Application crates pick a runtime and pull in the matching
adapter.

## Consequences

- Protocol logic is testable deterministically. Replay a captured
  byte stream through the state machine and assert on outputs.
- The same protocol crate works for sync apps, async apps, and
  WASM. The adapter is the only place that picks a model.
- Initial implementation cost is higher than picking `tokio` and
  going. State machines are more work to design than callbacks.
- Adapter crates add surface area: `N` protocols times `M`
  runtimes is `N * M` adapter crates if pursued exhaustively.
  We keep this in check by only writing the adapters we need
  (initially: blocking, possibly tokio later).
- Documentation has to explain the split. The trade is worth it;
  it's the rule that lets protocol crates be reached for in any
  context.

## What this does not say

- Application crates may use whatever runtime they like. The
  ban is on foundation and protocol crates.
- Adapter crates are real code, not boilerplate. They handle
  timer wheels, socket lifecycle, backpressure, and
  reconnection. The state machine is not a complete protocol
  implementation by itself.
