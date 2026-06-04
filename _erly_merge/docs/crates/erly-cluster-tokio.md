# `erly-cluster-tokio`

**Status**: in-progress (Wave 4 of the concurrency buildout; DoD + Performance-budget authorship pending before ready)

Async tokio client for BEAM-cluster introspection. The async counterpart of
`erly-cluster-blocking`. Drives the same `erly-cluster` codec
(process, app, ets, system, net_kernel, global) over an `AsyncAdapter`.

## Scope

**In scope** (matches `erly-cluster-blocking`):

- `ClusterTokioClient<A>` with `connect` + `with_adapter` constructors.
- `probe` (liveness sentinel).
- process verbs: `process_list`, `process_info`, `registered`, `whereis`, `is_alive`.
- app verbs: `which_applications`, `loaded_applications`, `supervision_tree`, `application_master`.
- ets verbs: `ets_all`, `ets_info`, `ets_fixed`, `ets_fixation`.
- system verbs: `system_info_one`, `memory`, `statistics`, `schedulers_online`, `nodes`.
- net_kernel delegates: `net_kernel_state`, `peer_node_name`, `net_ticktime`.
- global delegates: `globally_registered_names`, `whereis_globally`.

**Out of scope (deferred)**:

- `ets_first_keys` (requires async companion-probe; deferred pending async anchor
  or companion-module query support in the tokio tier).
- `system_info` (multi-key bulk form); deferred -- composable over `system_info_one`.
- `nodes_connected` (`erlang:nodes(connected)`); deferred for consistency with
  the blocking sibling's scope at time of build.

## Design notes

Unlike most `-tokio` crates, `ClusterTokioClient` does NOT wrap
`erly-rpc-tokio::AsyncClient`. The cluster codec returns
`(PendingId, DistMessage, ReplyParser<T>)` triples; `AsyncClient` expects
`RpcEnvelope`. Rolling the own async drive loop (with the adapter + Rpc behind a
`tokio::sync::Mutex`) preserves the cluster codec's per-verb reply parsers and
mirrors the identical rationale in `erly-cluster-blocking`. Layer 7 per the
xtask layer map.

## Performance budget

Cold-path "don't be embarrassing". Bottleneck is the network round trip.
Benchmark trigger: concrete evidence that the async drive loop overhead exceeds
1% of total call latency.
