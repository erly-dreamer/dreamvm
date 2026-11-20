# dreamvm-bif-pg

Layer: 8 (see `crates/xtask/src/check_layers.rs`)

## Ownership and surface

`dreamvm-bif-pg` hosts OTP's `pg` process-group scopes on `dreamvm-core-bif` and
`dreamvm-core-actor` (`src/core_pg.rs`), backed by `erly-pg-host-core`'s pure
scope state machine (`PgHostCore`).

`src/core_pg.rs` registers the eight `CoreBifRegistration` providers behind OTP
`pg` (`join/3`, `leave/3`, `monitor_scope/1`, `monitor/2`, `demonitor/2`,
`get_members/2`, `get_local_members/2`, and `which_groups/1`), exports
`CorePgRegistry` and `core_bif_link_anchor()`, and services local `'$gen_call'`
scope requests (`{join_local, ...}`, `{leave_local, ...}`, `{subscribe, scope}`,
`{subscribe, {group, Group}}`, `{unsubscribe, Ref}`) as well as cross-node
`discover`, `sync`, `join`, and `leave` peer overlay messages.

When no `CorePgRegistry` scope is installed for a standalone VM, the BIFs
delegate cleanly so loaded OTP `pg.beam` bytecode remains authoritative.

## Semantics and OTP authority

Behavior follows `lib/kernel/src/pg.erl` in the OTP 29 release pinned in
`mise.toml`:

- Arbitrary Erlang group terms (`group() :: term()`) round-trip through
  `dreamvm_core_heap::etf_wire` (`VmIdentity` and `NodeIdentityTable`) into
  `PgHostCore`.
- `join/3` and `leave/3` validate local PIDs against the VM's local node
  identity before applying membership updates and broadcasting peer deltas.
- `get_members/2` returns merged local and remote peer members;
  `get_local_members/2` returns local members only; `which_groups/1` enforces
  OTP's atom scope guard.
- `monitor_scope/1` and `monitor/2` return `{Ref, CurrentMembers}` and deliver
  FIFO `{Ref, join | leave, Group, Pids}` notifications to subscribers.
- `demonitor/2` unsubscribes and flushes queued notifications for `Ref` from the
  caller's mailbox before returning `ok`/`false`, matching OTP 29's flush
  contract.
- Actor exit cleanup removes dead subscribers and dead local group members
  deterministically.

## Boundaries

- Wire distribution framing belongs to `dreamvm-distribution`; actor execution
  and mailboxes belong to `dreamvm-core-actor` and `dreamvm-core-exec`.
- `#![forbid(unsafe_code)]` is enforced across library and test targets.

## Dependencies

- `dreamvm-core-word` (layer 4), `dreamvm-core-heap` (layer 5),
  `dreamvm-core-bif` (layer 5), and `dreamvm-core-actor` (layer 7): term words,
  ETF wire conversion, BIF registration, and actor mailbox/monitor integration.
- `erly-pg-host-core`, `erly-node-substrate`, `erly-etf`, `erly-symbols`, and
  `inventory`.

## Verification

- `tests/core_pg_otp29.rs` verifies local joins/leaves, multi-scope isolation,
  scope and group monitors, OTP 29 `demonitor/2` mailbox flushing, actor-exit
  cleanup, and peer overlay synchronization against pinned OTP 29.0.5.
- CLI and acceptance differentials (`dream_pg_demonitor_flush_diff`,
  `pg_cross_node_multiscope_diff`) exercise real `pg.beam` workflows across
  nodes.
- `tests/oracles/pg_oracle.toml` retains pinned OTP reference vectors.

```bash
mise exec -- cargo nextest run -p dreamvm-bif-pg
```
