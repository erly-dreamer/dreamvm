# dreamvm-port

Status: ready
Milestone: v0.3; v0.4 (G2-main port-EOL scheduler wiring)
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

DREAM's implementation of the Erlang Port driver mechanism: the bridge between
BEAM processes and OS-level resources. Owns `open_port/2`, `port_command/2`,
`port_close/1`, and `port_info/1-2`. The v0.3 backend is an OS-process + pipe
wrapper using tokio async I/O.

### Design background

OTP's port system (`erts/emulator/beam/io.c`, `erl_port.c`) multiplexes OS-level
I/O via a driver interface. DREAM's v0.3 target is the `{spawn_executable, Path}`
(and `{spawn, Cmd}`) port types. The tokio task model maps naturally to BEAM's
port-driver callback model: I/O completion events deposit messages into the owning
process's mailbox.

### Architecture

- `PortIdGenerator`: issues `erly_symbols::Port` IDs monotonically (ADR 0004;
  identity lives in `erly-symbols`; DREAM wraps in `dreamvm_term::Port`).
- `Port`: per-port state (`tokio::process::Child` + stdin/stdout handles +
  `mpsc::Receiver<PortMessage>` channel from the stdout-reader task).
- `PortTable`: per-scheduler `HashMap<u64, Port>` (single-scheduler at v0.3).
- `ops`: BIF bodies (`open_port`, `port_command`, `port_close`, `port_info_1`,
  `port_info_2`) plus message-shape builders.
- `dispatch`: BIF registry + `BifTable` (mirrors `dreamvm-persistent-term`
  shape). Port BIFs are registered but dispatched out-of-band at v0.3 (see
  deferral note below).

### Owner-exit handling

`PortTable::close_ports_for_owner(owner_id)` is the owner-EOL integration point.
The API is present and callable; no production caller exists at v0.3.
Scheduler wiring lands at G1 (OTP behaviour acceptance) when
`application:boot/1` surfaces a real lifecycle test. Owner ID is a `u64`
(the numeric field from `erly_symbols::Pid`).

### Async integration

Stdout reading: a tokio task per port reads stdout in a loop and sends
`PortMessage::Data` / `Eof` through an `mpsc::channel`. The scheduler drains the
channel each slot via `PortTable::drain_port_messages` and converts each message
to its BEAM mailbox term (`{Port, {data, Bytes}}` / `{Port, eof}` /
`{Port, {exit_status, N}}` / `{Port, closed}`), delivering it to the owner.

> Wiring note (A7): `drain_port_messages` existed since v0.3 but was never
> actually called in `Scheduler::run_one` -- so port stdout never reached a
> mailbox. A7 wired the call (alongside the new socket active-mode delivery),
> closing the *delivery-wiring* gap. The separate *idle-poll* gap is NOT
> closed: `run_one` only drains while the scheduler is already slotting, and
> the park loop wakes on timer deadlines only (A4), not on async-IO arrival.
> A fully-idle node (no pending timers) will not loop back to drain a
> late-arriving port/socket message until something else schedules it. In
> practice a live node always has pending timers (net_ticktime, gen_server
> timeouts, heartbeats) keeping the scheduler slotting, so delivery works --
> but incidentally, not by design. Closing the idle-poll gap (park wakes on
> async-IO arrival) is tracked as a follow-up (A8). Delivery wiring is covered
> by `port_stdout_delivered_to_owner_mailbox` in
> `dreamvm-sched/tests/async_io_delivery.rs`.

Stdin writes: async via `trap_io` / `BifReturn::Trap(future)` (v0.6-IN block_on
removal landed). When called from a scheduler slot, the write is driven by a
tokio task and the caller process is parked until completion. Off-slot (unit
tests), `trap_io` falls back to synchronous `block_on`. Matches OTP's
`erts_port_command` which suspends the BEAM process until the port accepts the
command.

## Implemented (v0.6-IN items closed)

- `open_port/2` for `{spawn, Cmd}` (via `/bin/sh -c Cmd`, matching C BEAM
  semantics) and `{spawn_executable, Path}` (direct exec with explicit args).
- Port option parsing: `{args, [String]}` (spawn_executable only), `{cd, Dir}`,
  `binary`, `eof`, `exit_status`, `{packet, N}` (0/raw/1/2/4/line).
  Unknown options raise `badarg` per OTP.
- `port_command/2`: async stdin write via `trap_io` / `BifReturn::Trap`.
- `port_close/1`: close the port; delivers `{Port, closed}` to owner.
- `port_connect/2`: transfer port ownership to a new Pid. Registered in BIF
  registry; delivery of `{Port, connected}` to old owner is caller-driven.
- `port_info/1`: returns `[{connected,Pid},{id,N},{name,Bin},{os_pid,N},{links,[]}]`.
- `port_info/2`: returns `{Item, Value}` or `undefined`. Items: `connected`,
  `id`, `name`, `os_pid`, `links`.
- Port message shapes: `{Port, {data, Data}}`, `{Port, eof}`, `{Port, closed}`,
  `{Port, {exit_status, N}}`.
- `PortTable::close_ports_for_owner`: owner-EOL hook (wired in scheduler).
- `{packet, N}` framing: `PacketMode` enum in `PortConfig`; applied at read
  time in the stdout-reader task. Raw, N1, N2, N4, Line modes.
- Owner stored as `erly_symbols::Pid` (was `u64`); enables `port_info connected`
  without scheduler context and correct `close_ports_for_owner` matching.
- Differential oracle: 8 entries verifying message shapes + connected key +
  spawn shell mode against OTP 29.0.1.
- **Interpreter dispatch wired (v0.6 peer chunk)**: `open_port/2`,
  `port_command/2`, `port_close/1`, `port_connect/2`, `port_info/1,2` now
  dispatch through `try_intercept_port` in the interp dispatch loop
  (`dreamvm-interp::ProcessBifCtx::port_table`). Previously these were
  registered in the BIF table but the stubs returned `badarg`; now they
  reach `dreamvm_port::ops::*` via the scheduler's `PortTable` reference.
  This is the gate item for `peer:start/1` (spawn_executable path).
- **Charlist path in `term_to_string`**: `open_port({spawn_executable,
  Charlist}, ...)` now works when the path is an Erlang charlist (list of
  unicode codepoints). OTP's `os:find_executable/1` returns charlists, so
  this is load-bearing for peer and any OTP code that builds exec paths.

## Scope (legacy section, preserved for reference)

- `open_port/2` for `{spawn, Cmd}` and `{spawn_executable, Path}` port types.
- Port option parsing: `{args, [String]}`, `{cd, Dir}`, `binary`, `eof`,
  `exit_status`, `{packet, N}`. Unknown options raise `badarg` per OTP.
- `port_command/2`: write binary/iolist to stdin.
- `port_close/1`: close the port; delivers `{Port, closed}` to owner.
- `port_connect/2`: transfer port ownership.
- `port_info/1`: returns `[{connected,Pid},{id,N},{name,Bin},{os_pid,N},{links,[]}]`.
- `port_info/2`: returns `{Item, Value}` or `undefined`. Items: `connected`,
  `id`, `name`, `os_pid`, `links`.
- Port message shapes: `{Port, {data, Data}}`, `{Port, eof}`, `{Port, closed}`,
  `{Port, {exit_status, N}}`.
- `PortTable::close_ports_for_owner`: owner-EOL hook.
- Differential oracle: 8 entries verifying message shapes against OTP 29.0.1.

## Out of scope

### Out of domain

- **Linked-in drivers.** Deprecated upstream; never to ship in DREAM.
- **`port_control/3`.** Deprecated upstream.
- **UDP / TCP socket ports.** `inet_drv` is separate; defers to networking
  stack work (v0.4+).

### Deferred (with engineering reason)

- **`#[bif]` dispatch integration -- DONE (v0.6 peer chunk).** Port BIFs are
  now dispatched through `try_intercept_port` in the interp dispatch loop;
  the `ProcessBifCtx::port_table` field carries `&mut PortTable` from the
  scheduler into each slot. The BIF registry (`dispatch.rs`) remains for
  introspection but the stubs are bypassed by the intercept. The `#[bif]`
  macro extension (`wants_context = true`) is still not implemented, but it
  is no longer needed for port BIF dispatch since the intercept path covers
  the full surface.
- **`{packet, N}` framing.** Deferred to v0.4. Engineering reason: not required
  by any v0.3 consumer.
- **`{fd, In, Out}` open_port mode.** OTP-internal edge case; not needed at v0.6.
- **Port descriptors / port_set_data / port_get_data.** Niche; no v0.3 consumer.
- **Criterion benchmark for pipe throughput.** Deferred to C4 (v0.3 benchmark
  chunk). Engineering reason: the benchmark harness lands as a separate chunk to
  avoid scope inflation of the B3 buildout.
- **Broader differential oracle** (byte-exact I/O, exit-status propagation).
  Deferred to v0.4 when a hermetic child-process fixture runner (scripted child
  programs in `dreamvm-test-fixtures`) is available. v0.3 oracle covers message
  shapes only per ADR 0008 deferral rationale.

## Definition of done

- [x] `open_port/2` for `{spawn_executable, Path}` and `{spawn, Cmd}` working
  end-to-end. Shell-splitting (`/bin/sh -c`) implemented for `spawn` mode.
- [x] stdin write (`port_command/2`) async via trap_io / BifReturn::Trap.
- [x] `port_command/2`, `port_close/1`, `port_connect/2`, `port_info/1-2` implemented.
- [x] `port_info/1-2` include `connected` key (owner stored as `erly_symbols::Pid`).
- [x] `{packet, N}` framing: `PacketMode` enum (Raw/N1/N2/N4/Line) in `PortConfig`;
  applied by stdout reader task.
- [x] Owner-exit wired in scheduler (`close_ports_for_owner`).
- [x] Oracle entries committed (8 entries; message shapes + connected key +
  spawn shell mode against OTP 29.0.1).
- [x] Scope doc at `Status: ready`.
- [x] All workspace gates green.

## Performance budget

- **Port open**: dominated by OS fork/exec cost; DREAM overhead under 100 µs
  (tokio task spawn + pipe setup). Unmeasured at v0.3; criterion harness defers
  to C4.
- **Throughput**: I/O-bound; benchmark defers to C4.

## Test strategy

- **45 unit tests** (port_id, port, table, ops, dispatch modules): spawn `echo`
  and `cat`, write/read, close, connect, info query (including `connected` key),
  message shape, iodata flattening, owner-exit cleanup, spawn shell-mode,
  packet mode framing, `{args, [...]}` badarg for spawn mode.
- **3 integration / oracle tests** (tests/oracle.rs): oracle shape tests +
  `integration_cat_echo` (spawn /bin/cat, write "line\n", read back via
  `drain_port_messages`).
- **Differential oracle**: 8 entries verifying `{Port, {data, Bin}}`,
  `{Port, closed}`, `connected` key shape, and spawn-shell delivery against
  OTP 29.0.1.

## Runtime stance

Async (tokio). Layer-7 crate. Tokio runtime handle injected at call site (not
pulled from a global). Per ADR 0002, async I/O lands at this layer and above.

## Dependencies (v0.3)

- `dreamvm-term` (path dep) -- `Term`, `Port` wrapper type.
- `dreamvm-mailbox` (path dep) -- declared for completeness; message delivery
  is caller-driven at v0.3 (scheduler deposits via `drain_port_messages`).
- `dreamvm-process` (path dep) -- declared for completeness; owner-exit hook
  is via `close_ports_for_owner` (no direct process-struct mutation).
- `dreamvm-atom-table` (path dep) -- atom interning for BIF helper functions.
- `dreamvm-error` (path dep) -- `Exception::badarg_no_interner()`.
- `erly-symbols` (workspace dep) -- `erly_symbols::Port` identity type.
- `tokio = "1"` (version = "1"; NOT in workspace.deps at v0.3 -- added to
  per-crate Cargo.toml. The erly family uses tokio "1"; keeping it consistent.)

## Open questions

- **`#[bif(wants_context = true)]` extension shape**: when the port BIFs get
  wired through `#[bif]` at v0.4, the macro needs a way to inject `&mut PortTable`
  and `&tokio::runtime::Handle`. The E1 `wants_process = true` extension is the
  precedent; the port variant may need a separate context trait or a combined
  scheduler-context argument. Decision at v0.4 B3-integration point.
- **stderr routing**: stderr is currently `Stdio::inherit()` (surfaces to the
  DREAM process stderr). OTP routes stderr through a separate port message type
  (`{Port, {data, ...}}` with a stderr tag in some configurations). At v0.3
  inherit is correct for debugging; v0.4 can add explicit stderr capture if a
  Phoenix workload requires it.

### v0.3 post-mortem follow-ups (v0.4 pickup)

Items surfaced during the v0.3 buildout that don't block v0.3
release but need v0.4 attention.

- **`RwLock` contention on `PortTable`** (post-mortem F, cross-
  ref). Single global `RwLock<HashMap<u64, Port>>` per scheduler.
  Acceptable at v0.3 single-pool; v0.4 multi-pool may surface
  writer-starvation if port-spawn workloads compete.

## BEAM-compat deviations

Known divergences from C BEAM semantics. Each entry records the deviation,
the engineering reason for deferral, and the milestone target.

- **`{Port, eof}` only delivered when `eof` option is set; no exit-signal
  without option.** PARTIAL. Correct per OTP: without the `eof` option, EOF
  sends a port-exit signal to the owner instead. The `eof` message path is
  implemented and working. The exit-signal delivery path (scheduler wiring for
  the `Signal::PortExit` variant) is not yet closed; the reader task emits no
  message when neither `eof` nor `exit_status` is set. This means the owner is
  not notified when a port's child exits without either option. The exit-signal
  path requires adding `Signal::PortExit` to the process signal infrastructure
  -- v0.6-IN, tracked in backlog.

- **`{connect, Pid}` option in `port_command/2`.** Not implemented. OTP supports
  `port_command(Port, {command, {connect, Pid}})` as a command-form of ownership
  transfer. The standalone `port_connect/2` BIF is implemented; the command form
  is deferred as no v0.6 consumer requires it yet.

## Release-readiness checklist (ADR 0005 7-item walk)

1. Scope doc present and current. [x]
2. Layer declared in `crates/xtask/src/main.rs::layer_map`. [x] (layer 7)
3. `#![forbid(unsafe_code)]` in `src/lib.rs`. [x]
4. `#![warn(missing_docs)]` in `src/lib.rs`. [x]
5. Differential oracle or explicit deferral documented. [x] (8 entries; broader
   deferral documented above.)
6. All gates green: `just gate` + `just preflight`. [x]
7. BEAM-compat deviations documented. [x] (see BEAM-compat deviations section
   above; `#[bif]` dispatch is out-of-band, documented in dispatch.rs.)
