# `erly-inspect`

**Layer:** 3 (read-only live BEAM node and cluster inspection)

## Purpose and ownership

`erly-inspect` provides typed sans-I/O `RpcCall` codecs and stateful observer workflows (`blocking`, `tokio`, `anchor`, `cluster`) for inspecting live OTP and DREAM nodes: `process_info`, `system_info`, `port_info`, `supervisor`, `sys`, `code`, `app_runtime`, `pg`, `global`, `net_kernel`, `persistent_term`, `file`, remote trace/profiler sessions, nanny-lease cleanup (`anchor`), and multi-node topology/fanout queries.

## Boundaries

- **In scope:** Bounded, atom-safe read-only node/cluster queries and self-cleaning observer leases over `erly-dist`.
- **Out of scope:** Hosting native BEAM actors or services (owned by `dreamvm`).

## Testing

Oracle codec tests and live-node integration tests against pinned OTP.
