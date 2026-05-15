# rizer-system-info-live

Status: ready
Release: v0.1
Layer: 5 (depends on `rizer-system-info`, `rizer-symbols`,
`rizer-etf`, `rizer-rpc`, `rizer-erldist`, `rizer-erldist-blocking`)
Peer-OTP: 26.0+ (inherits from `rizer-system-info`)

## What this crate is

The live client half of ADR 0017's sans-io / -live pair for
the VM-wide introspection BIFs. Pairs with `rizer-system-info`
(the sans-io codec, layer 4); this crate owns the
connection-driving wrapper:

- `SystemInfoLive<A: Adapter>` -- a connection-owning client
  generic over the `rizer-erldist::Adapter` trait (re-exported via `rizer-erldist-blocking`).
- `SystemInfoLive::connect(local, peer, cookie, options)`.
- Typed methods: `system_info`, `system_info_many`,
  `statistics`, `memory`, `memory_one`, `nodes`,
  `nodes_filtered`, `nodes_with_info`, `system_flag`,
  `schedulers_online`.
- `SystemInfoLiveError` -- seven variants (three codec-side
  re-surfaced via `From<SystemInfoError>`, four live-only).

Tool builders that want only the encoders / decoders without
the I/O stack compose against `rizer-system-info` directly.

Reference: `~/github/erlang/otp/erts/preloaded/src/erlang.erl`.

## Scope

This crate adds nothing to the BIF coverage that
`rizer-system-info` does not already provide -- it is the I/O
adapter for the codec. Full BIF coverage, behavioural
guarantees, type rationale, performance budget, and test
strategy live in `docs/crates/rizer-system-info.md`.

What this crate adds on top of the codec:

- The `SystemInfoLive` type and its `connect` constructor.
- The ten live methods (`system_info`, `system_info_many`,
  `statistics`, `memory`, `memory_one`, `nodes`,
  `nodes_filtered`, `nodes_with_info`, `system_flag`,
  `schedulers_online`).
- The four live-only `SystemInfoLiveError` variants.
- `From<SystemInfoError> for SystemInfoLiveError`.

## Out of scope

### Out of domain

- **Sans-io codec.** Encoders, decoders, typed shapes, typed
  key enums, and the codec error type live in
  `rizer-system-info`.
- **Wire-format hardening / DoS resistance.** Trust model:
  cookie-authenticated peer.

### Deferred (with engineering reason)

- **Async drive loop.** *Engineering reason:* no async
  consumer has surfaced. Lands as a sibling adapter when a
  long-running server consumer needs non-blocking I/O.
- **Streaming `nodes_with_info`.** *Engineering reason:* no
  cluster-of-thousands consumer profile yet.

## Definition of done for v0.1

- All ten live methods work end-to-end against a real OTP node.
- Mock-adapter lifecycle tests confirm the standard invariants
  (reentrant in sequence, no extra envelopes on drop,
  connection-usable after error).
- Reply-unwrapping tests cover top-level shapes and malformed
  paths for each BIF.
- Decoder edge-case tests cover each `SystemInfoKey` /
  `StatisticsKey` / `MemoryType` / `NodeFilter` variant.
- `From<SystemInfoError>` flattens each codec variant into
  the matching live variant.
- All five workspace gates green.

## Trust model

Inherits from `rizer-erldist-blocking`'s peer model.

## Performance budget

Per-call overhead dominated by the underlying RPC round trip.
Crate-local work is microseconds. Benchmarks deferred-with-
trigger per ADR 0015.

## Test strategy

- **Mock-adapter tests** (`tests/lifecycle.rs`,
  `tests/reply_unwrapping.rs`): drive each live method through
  `rizer_otp_harness::mock::MockAdapter`; assert lifecycle
  invariants and reply-shape envelopes. Pure decoder edge-cases
  live next to the codec in
  `rizer-system-info::tests::decoding` (re-homed post-ADR-0017).
- **Real-OTP integration** (`tests/realotp.rs`, `#[ignore]`):
  end-to-end against an ephemeral `erl` node from
  `rizer-otp-harness::OtpFixture`. Per ADR 0016, no codec
  oracle.

## Runtime stance

`!Send` (the underlying `DistConnection` is `!Send`); `!Sync`.

## Open questions

1. **Connection re-use across `XLive` families.** Same as the
   rest of the phase-9.5 live family.

## Cross-references

Foundation primitives this live crate composes with:

- **Adapter trait.** Canonical at `rizer-erldist` (sans-io
  tier, next to `DistMessage` / `DistEvent`); concrete impls
  in `rizer-erldist-blocking::DistConnection` (plaintext) and
  `rizer-erldist-tls-blocking::TlsDistConnection` (TLS).
  `SystemInfoLive` is generic over the trait, so either
  transport works without code change at the call site.
- **Multi-peer.** Drive multiple `SystemInfoLive` instances
  from a `rizer-dist-pool::Pool` for cluster-wide system-info
  scans ("how many schedulers does each cluster member have?").
- **Discovery + fan-out.** `rizer-cluster-strategy` for peer
  discovery; `rizer-cluster-fanout` for the "ask every peer
  at once" pattern.
- **Connection health.** `DistConnection::health_check` and
  `DistConnection::stats` for observability around long-running
  monitoring; `lifecycle_events()` returns a
  `DistConnectionEvent` stream for reacting to disconnect /
  reconnect.
- **Backpressure.** `DistConnection::send_blocking` for
  OTP-faithful sender suspension when the dist port is busy.

This crate installs no peer-side state, so the `rizer-anchor`
cleanup-on-disconnect pattern is not relevant here.
