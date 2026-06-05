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

Stdin writes: synchronous via `Handle::block_on` at v0.3 (single-threaded
scheduler). This violates the scheduler-thread blocking decline rule (ADR 0011
amendment / ADR 0012); the full async write path is a v0.6-IN fix. Current
single-threaded workloads are not affected in practice because port stdin
writes are short and infrequent, but this is a known decline-rule violation
that must be addressed before multi-scheduler launch.

## Scope

- `open_port/2` for `{spawn, Cmd}` and `{spawn_executable, Path}` port types.
- Port option parsing: `{args, [String]}`, `{cd, Dir}`, `binary`, `eof`,
  `exit_status`. Unknown options raise `badarg` per OTP.
- `port_command/2`: write binary/iolist to stdin.
- `port_close/1`: close the port; delivers `{Port, closed}` to owner.
- `port_info/1`: returns `[{id,N},{name,Bin},{os_pid,N},{links,[]}]`.
- `port_info/2`: returns `{Item, Value}` or `undefined`. Items: `id`, `name`,
  `os_pid`.
- Port message shapes: `{Port, {data, Data}}`, `{Port, eof}`, `{Port, closed}`,
  `{Port, {exit_status, N}}`.
- `PortTable::close_ports_for_owner`: owner-EOL hook.
- Differential oracle: 5 entries verifying message shapes against OTP 29.0.1.

## Out of scope

### Out of domain

- **Linked-in drivers.** Deprecated upstream; never to ship in DREAM.
- **`port_control/3`.** Deprecated upstream.
- **UDP / TCP socket ports.** `inet_drv` is separate; defers to networking
  stack work (v0.4+).

### Deferred (with engineering reason)

- **`#[bif]` dispatch integration.** Port BIFs require mutable `PortTable` +
  tokio handle -- not available through the standard `BifFn` signature. The
  BIF registry is present for introspection; real dispatch is out-of-band from
  the scheduler. Wiring via `#[bif(wants_context = true)]` is v0.6-IN.
- **`{packet, N}` framing.** Deferred to v0.4. Engineering reason: not required
  by any v0.3 consumer.
- **Port ownership transfer (`{connect, Pid}`).** Deferred to v0.4. Engineering
  reason: not required by any v0.3 consumer.
- **`{fd, In, Out}` open_port mode.** OTP-internal edge case; not needed at v0.3.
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
  end-to-end.
- [x] stdin write (`port_command/2`), stdout read (tokio reader task).
- [x] `port_command/2`, `port_close/1`, `port_info/1-2` implemented.
- [x] Owner-exit API present (`close_ports_for_owner`); scheduler wiring
  defers to G1 (see BEAM-compat deviations).
- [x] Oracle entries committed (5 entries; message shapes against OTP 29.0.1).
- [x] Scope doc at `Status: ready`.
- [x] All workspace gates green.

## Performance budget

- **Port open**: dominated by OS fork/exec cost; DREAM overhead under 100 µs
  (tokio task spawn + pipe setup). Unmeasured at v0.3; criterion harness defers
  to C4.
- **Throughput**: I/O-bound; benchmark defers to C4.

## Test strategy

- **33 unit tests** (port_id, port, table, ops, dispatch modules): spawn `echo`
  and `cat`, write/read, close, info query, message shape, iodata flattening,
  owner-exit cleanup.
- **3 integration / oracle tests** (tests/oracle.rs): 2 oracle shape tests + 1
  `integration_cat_echo` (spawn /bin/cat, write "line\n", read back via
  `drain_port_messages`).
- **Differential oracle**: 5 entries verifying `{Port, {data, Bin}}` and
  `{Port, closed}` shapes against OTP 29.0.1.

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

Known divergences from C BEAM semantics at v0.3. Each entry records the
deviation, the engineering reason for deferral, and the milestone target.

- **Port owner-exit doesn't auto-close ports.** v0.6-IN. OTP closes all ports
  owned by an exiting process as part of `erts_exit_process`.
  `close_ports_for_owner` implements the API but the scheduler wiring for
  non-inet/ssl ports in the process-exit sweep is not yet fully exercised for
  all lifecycle paths.

- **`{Port, eof}` only delivered when `eof` option is set.** v0.6-IN.
  Correct per OTP: without the `eof` option, EOF sends a port-exit signal to
  the owner instead. The exit-signal delivery path (scheduler wiring) is not
  yet fully closed; the reader task emits no message when neither `eof` nor
  `exit_status` is set.

- **`port_info/1` omits `connected` key.** v0.6-IN. OTP's `port_info/1`
  includes `{connected, Pid}`. The owner is stored as a raw `u64` and cannot
  be reconstructed into a full `Pid` term without scheduler context. The key is
  omitted rather than emitting a malformed value.

## Release-readiness checklist (ADR 0005 7-item walk)

1. Scope doc present and current. [x]
2. Layer declared in `crates/xtask/src/main.rs::layer_map`. [x] (layer 7)
3. `#![forbid(unsafe_code)]` in `src/lib.rs`. [x]
4. `#![warn(missing_docs)]` in `src/lib.rs`. [x]
5. Differential oracle or explicit deferral documented. [x] (5 entries; broader
   deferral documented above.)
6. All gates green: `just gate` + `just preflight`. [x]
7. BEAM-compat deviations documented. [x] (see BEAM-compat deviations section
   above; `#[bif]` dispatch is out-of-band at v0.3, documented in dispatch.rs.)
