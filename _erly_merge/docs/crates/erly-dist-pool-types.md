# erly-dist-pool-types

Status: ready
Release: v0.1
Layer: 4 (sans-io, same as capability codecs)
Peer-OTP: not applicable

## What this crate is

Shared sans-io types for the pool tier. Holds the public types
that both `erly-dist-pool-blocking` and `erly-dist-pool-tokio`
expose: `PoolConfig`, `PoolEvent`, `PeerDownReason`,
`PeerSnapshot`, `PeerState`, `ReconnectPolicy`, `FanOutResult`,
`SkipReason`, `PoolError`, `ConnectError`, `PeerFailure`,
`ShutdownResult`.

Extracted so the two runtime-specific pool crates are SIBLINGS
of each other (not one being upstream of the other). Both depend
on this crate; they do not depend on each other.

Why this exists: tokio's pool re-exporting types FROM the
blocking pool would invert the canonical pattern (older sibling
becomes the upstream type-definition crate). When the two pools
inevitably diverge in event shape (e.g., tokio adds
`TaskPanicked` where blocking has `WorkerPanicked`, or
Multiplexed introduces new event variants), having the shared
types upstream of both is the cleaner extension point.

## Scope

### Public surface

The crate root re-exports `erly_symbols::NodeName`: every event,
snapshot and failure below names its peer by one, and a consumer
reading a `PoolEvent` should not need a direct `erly-symbols`
dependency to spell it.

The full type declarations from the dist-pool scope docs
(`erly-dist-pool-blocking.md` and `erly-dist-pool-tokio.md`)
live here. Both scope docs reference this crate as the home of
the shared types:

```rust
pub use erly_symbols::NodeName;      // keys every peer-addressed type

pub struct PoolConfig {
    pub reconnect: ReconnectPolicy,
    pub tick_interval: Duration,
    pub max_pending_events: usize,
    pub fan_out_wait_connecting: bool,
    pub jitter_seed: Option<u64>,
    // PoolLayout is tokio-only and lives in the tokio pool;
    // not in shared types.
}

pub enum ReconnectPolicy { /* per the dist-pool scope docs */ }
pub enum PoolEvent { /* ... */ }
pub enum PeerDownReason { /* ... */ }
pub enum PeerFailure {
    Connect(ConnectError),
    Down(PeerDownReason),
}
pub struct PeerSnapshot { /* ... */ }
pub enum PeerState { /* ... */ }
pub struct FanOutResult<R, E> {
    pub successes: Vec<(NodeName, R)>,
    pub failures: Vec<(NodeName, E)>,
    pub skipped: Vec<(NodeName, SkipReason)>,
}
pub enum FanOutError {
    Timeout,
    PeerGone,
}
pub enum SkipReason { /* ... */ }
pub enum PoolError {
    NoSuchPeer { node: NodeName },
    PeerUnavailable { node: NodeName, state: PeerState },
    PeerExited { node: NodeName },
}
pub struct ConnectError { /* typed source behind Arc */ }
impl ConnectError {
    pub fn new<E: std::error::Error + Send + Sync + 'static>(
        source: E,
    ) -> Self;
    pub fn message(message: impl Into<String>) -> Self;
    pub fn source_ref(
        &self,
    ) -> &(dyn std::error::Error + Send + Sync + 'static);
}
pub struct ShutdownResult { /* ... */ }
```

### What's in v0.1

- All shared type declarations.
- `impl Display` / `impl Debug` for the error and event
  types.
- `PartialEq` / `Eq` where stable. Events, snapshots, and
  connector failures carry clocks or typed errors and are not
  structurally comparable.

### Out of scope

#### Out-of-domain
- **Pool logic.** This crate is types only; no functions
  besides standard derives.
- **Runtime-specific types** (e.g., `PoolLayout`,
  `BroadcastReceiver<PoolEvent>`). Those live in the
  appropriate runtime pool crate.

## Definition of done

- [x] `just preflight` passes.
- [x] Layer 4 in xtask layer_map.
- [x] Both `erly-dist-pool-blocking` and `erly-dist-pool-tokio`
  depend on this crate and re-export its types from their
  prelude.
- [x] Type shape matches the dist-pool scope docs verbatim.
- [x] No tokio, std::thread, or any runtime-specific dep.

## Trust model

Sans-io types only; no trust questions.

## Test strategy

This crate contains only type declarations, `impl Display`, and
standard derives. There are no parsers, encoders, or state
machines to unit-test at the codec level. Test obligations:

- **Compile-time coverage**: the crate compiles correctly as a
  dependency of both pool crates; any type-shape regression
  fails their test suites.
- **Round-trip serde tests** (speculative ergonomics): no
  `serde` feature exists yet. A serde feature + round-trip
  tests wait for a caller that needs to serialize
  `PoolEvent` / `PeerSnapshot` for cross-process reporting.
- The public enums are intentionally exhaustive (no
  `#[non_exhaustive]`): both pool crates own the full event
  surface and non-exhaustive guards would force unnecessary
  wildcard arms on callers. If a variant is added the pool
  crates update their match sites at the same time.

## Performance budget

Types only; no runtime work to budget.

## Runtime stance

Sans-io. No runtime dep.

## Dependencies

- `erly-symbols` (NodeName)
- Standard library only otherwise
- `thiserror` for error derives

## Open questions

1. **serde feature?** (speculative ergonomics): no `serde`
   feature exists yet. A feature + impls wait for a caller
   that needs to serialize `PoolEvent` / `PeerSnapshot` for
   cross-process reporting.

## Notes on shape

A small types crate by design. Most of its lines are
declarations; behaviour lives in the two pool crates that
consume it. Pattern matches what a hypothetical
`erly-erldist-types` would do if `erly-erldist` weren't
already serving that role for the protocol tier.
