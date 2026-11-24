# `erly-inspect`

**Layer:** 3 (per `crates/xtask/src/check_layers.rs`; `erly-*` read-only live BEAM node and cluster inspection)

## Purpose and ownership

`erly-inspect` provides typed sans-I/O `RpcCall` codecs (`rpc_call::{RpcCall, RpcEnvelope}`), stateful observer workflows (`blocking`, `tokio`), nanny-lease cleanup (`anchor`), and multi-node topology/fanout queries (`cluster`) for inspecting live OTP and DREAM nodes: `process_info`, `system_info`, `port_info`, `supervisor`, `sys`, `code`, `code_server_model`, `app_runtime`, `pg`, `global`, `net_kernel`, `persistent_term`, `file`, `tracer_client`, and remote trace/profiler sessions (`trace`, `cprof`, `eprof`, `fprof`, `msacc`, `instrument`, `cover`).

Default features enable all pure sans-I/O codecs and `RpcCall` descriptors (`default = []`). Additive features `blocking`, `tokio`, `anchor`, `cluster`, and `cover` opt into synchronous/Tokio RPC clients, peer companion leases, cluster fan-out, and remote coverage sessions without symbol collisions when all features are enabled together.

## Boundaries

- **In scope:** Bounded, atom-safe read-only node/cluster queries, `file`/`system_info` wire shapes consumed by DREAM BIF/loader crates, and self-cleaning observer leases over `erly-dist`.
- **Out of scope:** Hosting native BEAM actors or services (owned by `dreamvm`).

## Dependencies

- Core codecs: `erly-dist`, `erly-etf`, `erly-symbols`, `erly-trace` (`events`), `thiserror`.
- Optional runtime/session dependencies (centralized through `src/deps.rs`): `erly-dist` (`blocking`, `tokio`, `pool`), `erly-trace` (`profilers`, `instrument`, `cover`), `erly-beam` (`companion`), `erly-syntax` (`erlang`), `tokio`.

## Verification

Unit, oracle, and proptest suites run in `tests/suite/main.rs`; live-OTP integration tests run in `tests/realotp/main.rs` (skipping cleanly when OTP is absent).

```bash
cargo nextest run -p erly-inspect --all-features
```
