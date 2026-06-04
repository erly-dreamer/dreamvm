# `block_on` / `run_blocking_io` elimination survey

Read-only research report (2026-06-04). Owner: post-v0.5 substrate sweep
(task #2 in the session task list).

## Summary

**Total production call sites: 14** across 3 BIF crates
(`dreamvm-bif-inet`, `dreamvm-bif-ssl`, `dreamvm-bif-pg`) plus
`dreamvm-port`. Breakdown:

- **Category 1 -- sync syscall via tokio types (drop `block_on`, use
  `std` or direct lock):** 8 sites across `dreamvm-bif-inet` and
  `dreamvm-bif-ssl`. These are `close`, `peer_addr`, `local_addr`,
  `port`, and `peercert`. The futures they drive either lock a tokio
  `Mutex` and immediately call a synchronous kernel method, or
  take/drop `Option` fields.
- **Category 2 -- genuine async (needs `trap_io`):** 3 sites in
  `dreamvm-bif-pg` (all three `pg:*` query BIFs) and 2 in
  `dreamvm-port` (`Port::write`, `Port::close`).
- **Category 3 -- other / unclear:** 1 site in `dreamvm-port`
  (`Port::spawn` / `cmd.spawn()`).

The `run_blocking_io` helper is duplicated verbatim in
`dreamvm-bif-inet/src/tcp.rs:309` and `dreamvm-bif-ssl/src/tls.rs:220`.
Every caller of both copies is a Category 1 site; eliminating the
Category 1 callers deletes both helpers entirely.

## Per-crate inventory

### `dreamvm-bif-inet`

`run_blocking_io` definition: `tcp.rs:309-316`

- **inet-1: `bif_close_1_inner`** (`tcp.rs:794-845`, `run_blocking_io`
  at 821 + 836). Implements `gen_tcp:close/1`. `socket_close` /
  `listener_close` futures lock-then-drop; no kernel I/O is awaited.
  Category 1. Fix: switch inner mutexes to `std::sync::Mutex`.
- **inet-2: `close_owned_sockets_for_owner`** (`tcp.rs:892-958`, at
  922 + 949). Owner-EOL sweep. Same futures as inet-1. Category 1.
- **inet-3: `bif_peername_1_inner`** (`tcp.rs:1331-1347`, at 1343).
  Tokio mutex lock then sync `peer_addr()`. Category 1.
- **inet-4: `bif_sockname_1_inner`** (`tcp.rs:1363-1386`, at 1374).
  Same shape as inet-3. Category 1.
- **inet-5: `bif_port_1_inner`** (`tcp.rs:1397-1420`, at 1408).
  Same shape as inet-3/4. Category 1.

### `dreamvm-bif-ssl`

`run_blocking_io` definition: `tls.rs:220-227` (verbatim copy)

- **ssl-1: `bif_close_1_inner`** (`tls.rs:1018-1069`, at 1043 + 1058).
  SPLIT. Listener close (1058) is Category 1. Socket close (1043)
  is Category 2: `WriteHalf::shutdown().await` sends `close_notify`
  alert on the wire. Fix: route socket close via `trap_io`; the
  listener close becomes sync via the mutex-type change.
- **ssl-2: `close_owned_sockets_for_owner`** (`tls.rs:1106-1172`, at
  1136 + 1163). Listener half Category 1. Socket-close path called
  from scheduler exit -- can't park (no live process). Fix:
  fire-and-forget `handle.spawn(...)` for the goodbye.
- **ssl-3: `bif_peercert_1_inner`** (`tls.rs:1188-1209`, at 1200).
  Lock + clone. Category 1. Fix: switch `peer_cert_der` field type.

### `dreamvm-bif-pg`

No `run_blocking_io` helper; uses `PgScope::block_on` (`scope.rs:142-147`)
which calls `Handle::block_on` directly.

- **pg-1: `bif_which_groups`** (`dispatch.rs:155-171`, at 168).
  Genuine async RPC over dist. Category 2. Fix: `trap_io` -- but
  `PgBifDispatch::dispatch` is struct-based, not the `BifFn` pointer
  table, so wiring is non-trivial.
- **pg-2: `bif_get_members`** (`dispatch.rs:188-201`, at 198).
  Same shape. Category 2.
- **pg-3: `bif_get_local_members`** (`dispatch.rs:216-230`, at 226).
  Same shape. Category 2.

### `dreamvm-port`

(`block_on` at `port.rs:373, 419, 473, 505` + `ops.rs:710` +
`table.rs:287` are inside `#[cfg(test)]`; not production.)

- **port-1: `Port::spawn`** (`port.rs:192-193`). `cmd.spawn()` is
  synchronous in tokio (`std::process::Command::spawn` internally);
  `block_on` is pointless. Category 3 -> trivial fix: drop the
  `async { ... }` wrapper.
- **port-2: `Port::write`** (`port.rs:296`). `stdin.write_all(...).await`
  is genuine async (may block if pipe buffer full). Category 2.
- **port-3: `Port::close`** (`port.rs:313-316`). `child.kill().await
  + child.wait().await`. Category 2. Fix: fire-and-forget spawn (the
  "owner" port process is already dead; OTP `port_close` semantics
  don't require synchronous reap).

## Recommended landing order

1. **`dreamvm-bif-inet`** (inet-1 .. inet-5): all 7 callers
   Category 1; switch `Arc<tokio::sync::Mutex<...>>` to
   `Arc<std::sync::Mutex<...>>` on listener/socket halves; all
   `run_blocking_io` calls evaporate; helper deleted. **Critical
   path** -- unblocks ssl cleanup right after.
2. **`dreamvm-bif-ssl` Category 1** (ssl-1 listener + ssl-3 peercert):
   same pattern as inet; small commit.
3. **`dreamvm-bif-ssl` socket close + sweep** (ssl-1 socket + ssl-2):
   `trap_io` for the BIF body; fire-and-forget spawn for the sweep.
4. **`dreamvm-port`** (port-1 trivial fix; port-2 + port-3 require
   trap_io wiring on the port crate).
5. **`dreamvm-bif-pg`** (pg-1/2/3): substantial -- struct-dispatch
   path doesn't use shared `trap_io` helper; needs `Arc<PgScope>`
   threading + `Send + 'static` bound verification.

## Open questions for the implementer

- **Q1 (inet):** `SocketInner` read-half mutex is held across `.await`
  in `spawn_socket_reader`. If switched to `std::sync::Mutex`, this
  becomes a blocking-inside-async antipattern. Options: (a) keep
  read half as tokio mutex; (b) restructure the reader's `select!`;
  (c) accept `block_in_place` in the reader. Decide before the
  inet chunk lands.
- **Q2 (port):** Verify `async_bif::current_pid()` is set when
  `port_command/2` is called from a scheduler slot before committing
  to `trap_io` for Port::write.
- **Q3 (pg):** Verify `PgScope<DistConnection>` is `Send + 'static`
  before pg chunk.
- **Q4 (ssl-2):** Fire-and-forget close_notify leaves TCP fd open
  until the spawned task runs. Acceptable at v0.5 connection counts;
  consider `block_in_place` if deterministic close becomes needed.

## Effort estimate

| Chunk | Sites | Effort |
| ----- | ----- | ------ |
| inet (all Category 1; helper deleted) | 7 | Single chunk, ~2-4h |
| ssl peercert + listener close | 2 | Small commit, ~30min |
| ssl socket close trap + sweep | 2 | Single chunk, ~2h |
| port-1 (`cmd.spawn()`) | 1 | Small commit, ~15min |
| port write + close async | 2 | Single chunk, ~2h |
| pg three BIFs | 3 | Substantial chunk, ~4-6h |

**Total: 3 small commits + 3 substantive chunks. Realistic session
estimate: 2-3 focused sessions.**
