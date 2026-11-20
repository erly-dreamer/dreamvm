# `dreamvm-code-server-cluster`

Layer: 9

## Purpose

`dreamvm-code-server-cluster` implements the pure, sans-I/O two-phase-commit
(2PC) hot-code-reload state machine (`CoreClusterReload`), zero-AST ETF v131
wire codec (`encode_core_reload_msg`, `decode_core_reload_msg`, and
`decode_core_reload_msg_safe`), canary epoch tracker, and per-node
[`dreamvm-core-code`](dreamvm-core-code.md) `CodeServer` commit/rollback driver
(`CoreClusterNode`).

It coordinates `code:load_binary`-style atomic module upgrades and reverse-2PC
rollbacks across a DREAM cluster without depending on network sockets or an
async runtime. Transport fan-out (`broadcast` and `send_reg`) and `nodedown`
notifications belong to [`dreamvm-node`](dreamvm-node.md) and the cluster
driver.

## Protocol overview

```text
Submit -> Validate & Stage (Prepare) -> VoteYes / VoteNo
       -> Commit or Abort -> per-process code_change -> Soft Purge
```

1. **Prepare (distribute and stage).** A coordinator serializes one cluster
   update (`UpdateId`) at a time and emits a broadcast `Prepare` carrying the
   target module name, candidate `.beam` bytes, and optional migration tag.
   Each participant checks its local `CoreSlotStatus` (`probe_core_slot_status`),
   validates and lowers the candidate `.beam` via
   `dreamvm_core_code::beam_loader::load_beam_module`, stages it without
   mutating the active `CodeServer` generation, and replies `Prepared` (`ok` or
   `{error, Reason}`) to the coordinator.
2. **Commit.** Once every invited participant in `expected` votes `ok` (verified
   against both the invitation set and the transport sender), the coordinator
   broadcasts `Commit`. Each participant atomically installs the staged
   `CodeModule` into `dreamvm_core_code::CodeServer` (preserving the prior
   `current` generation in `old` for processes pinned to their canary epoch) and
   emits `DriveCodeChange` (`Up`) for affected OTP behaviours.
3. **Abort and bounded-prepare timeout.** Any negative vote or loss of an
   expected participant (`on_nodedown`) causes the coordinator to broadcast
   `Abort` and roll back staged state. Each prepared participant also arms a
   bounded deadline (`prepare_timeout`, default 60s) and self-aborts on `tick`
   or coordinator `on_nodedown`. If a delayed `Commit` arrives for an in-doubt
   self-aborted update, the state machine emits `Divergence` rather than
   silently ignoring the split.
4. **Reverse-2PC rollback.** `submit_rollback` runs a fresh 2PC transaction
   (`RollbackPrepare` -> `RollbackCommit`) that verifies an `old` generation
   exists (`ReverseMigrationFailed` otherwise), re-promotes `old` to `current`
   in `CodeServer`, and emits `DriveCodeChange` (`Down`).

## Wire codec

- `core_cluster_reload` encodes and decodes 2PC control messages directly over
  `dreamvm_core_heap::etf_wire` (`DetachedEtfSlab`, `encode_etf_v131`, and
  `decode_etf_v131_to_detached`) with bounded `MAX_CORE_RELOAD_WIRE_BYTES` caps
  and OTP `[safe]` atom-table admission (`decode_core_reload_msg_safe` plus
  `intern_core_reload_protocol_atoms`).
- `codec` provides the companion `erly_etf::Term` tagged-tuple representation
  for callers working at the source-erased ETF term boundary under the
  well-known registered name `dreamvm_code_server_cluster`.

## Dependencies

- [`dreamvm-core-word`](dreamvm-core-word.md) (Layer 4),
  [`dreamvm-core-heap`](dreamvm-core-heap.md) (Layer 5), and
  [`dreamvm-core-code`](dreamvm-core-code.md) (Layer 6).
- `erly-etf`, `erly-symbols`, and `thiserror` (`dreamvm-test-fixtures` in
  dev-dependencies).

## Verification

Unit and multi-node state-machine tests exercise forward 2PC upgrades, blocked
unpurged slots, `on_load` staging and `DropGuard` abort cleanup, canary epoch
pinning across soft purges, reverse-2PC rollbacks, `nodedown` handling, prepare
timeouts, divergence detection, and safe ETF v131 wire fuzz/bound checks using
real `.beam` fixtures:

```console
cargo nextest run -p dreamvm-code-server-cluster
just gate
```
