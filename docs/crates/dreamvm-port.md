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
  shape). The registry remains for introspection, but the port BIFs are
  dispatched through `try_intercept_port` in the interpreter dispatch loop
  (see "Implemented" below); the registry stubs are bypassed.

### Owner-exit handling

`PortTable::close_ports_for_owner(owner)` is the owner-EOL integration point.
The scheduler calls it when a process exits, closing every port the process
owned and delivering `{Port, closed}` to the (now-dead) owner per OTP.
The owner is stored as a full `erly_symbols::Pid` so matching is by identity
equality rather than a raw numeric `u64`.

### Async integration

Stdout reading: a tokio task per port reads stdout in a loop and sends
`PortMessage::Data` / `Eof` through an `mpsc::channel`. The scheduler drains the
channel each slot via `PortTable::drain_port_messages` and converts each message
to its BEAM mailbox term (`{Port, {data, Data}}` / `{Port, eof}` /
`{Port, {exit_status, N}}` / `{Port, closed}`), delivering it to the owner.
`Data` is a proper byte list by default and a binary when the port is opened
with the `binary` option.

> Wiring note: the scheduler calls `drain_port_messages` each slot, and the
> *idle-poll* gap is closed. `PortTable` exposes a shared `tokio::sync::Notify`
> (`data_notify`) that each reader task fires on every channel send; the
> scheduler's park paths (`park_until_next_timer`, `park_for_io`) `select!` on
> it, so a fully-idle node wakes immediately on late-arriving port data rather
> than waiting for the next timer deadline. Delivery is covered by
> `port_stdout_delivered_to_owner_mailbox` in
> `dreamvm-sched/tests/async_io_delivery.rs`.

Stdin writes: async via `trap_io` / `BifReturn::Trap(future)` (v0.6-IN block_on
removal landed). When called from a scheduler slot, the write is driven by a
tokio task and the caller process is parked until completion. Off-slot (unit
tests), `trap_io` falls back to synchronous `block_on`. Matches OTP's
`erts_port_command` which suspends the BEAM process until the port accepts the
command.

> Tail-position trap-resume (mod_cgi fix). `port_command/2` is NOT a
> higher-order BIF. When it traps in *tail* position (a `call_ext_only`, e.g.
> `mod_cgi:send_request_body_to_script/2` whose last expression is
> `port_command(Port, EntityBody)`), the interp's port intercept
> (`dreamvm-interp::try_intercept_port`) pops the tail-caller's return frame and
> resumes at its continuation -- mirroring OTP's CP-into-tail-caller semantics
> and the file-async tail-trap path. The earlier code parked with
> `resume_ip = APPLY_FUN_RETURN_SENTINEL` without arming the sentinel-return
> one-shot, so the resume dispatched straight into the out-of-range sentinel ip
> (`InstructionPointerOutOfRange { ip: u64::MAX }`) -- the apply-fun barrier is
> for HO-BIF closure bodies (`pending_apply_fun`), which a port BIF never has.
> Pinned by `dreamvm-sched`'s
> `tail_position_port_command_trap_resumes_into_caller` and end-to-end by
> `dreamvm`'s `httpd_cgi_diff` (mod_cgi POST -> stdin body).

## Implemented (v0.6-IN items closed)

- `open_port/2` for `{spawn, Cmd}` (via `/bin/sh -c Cmd`, matching C BEAM
  semantics) and `{spawn_executable, Path}` (direct exec with explicit args).
- Port option parsing: `{args, [String]}` and `{arg0, String}`
  (`spawn_executable` only), `{cd, Dir}`, `{env, [{Key, Val | false}]}`,
  `binary`, `eof`, `exit_status`, `stream`,
  `in`, `out`, `hide`, `overlapped_io`, `use_stdio`/`nouse_stdio`,
  `stderr_to_stdout`, `{parallelism, true|false}`,
  `{busy_limits_port | busy_limits_msgq, disabled | {Low, High}}`,
  `{packet, 1|2|4}`, the bare `line` atom (line mode, max 512), and
  `{line, L}`. `{packet, N}` accepts only 1/2/4 -- `{packet, 0}` and
  `{packet, line}` raise `badarg`, as in OTP (`erl_bif_port.c` lines 849-866).
  Line mode delivers `{Port, {data, {eol | noeol, Line}}}`
  (`deliver_read_message` line-buffer path): a complete line up to `L` bytes is
  `eol`; an over-long line splits into `noeol` chunks of `L` bytes; a trailing
  partial line at EOF is `noeol`. Unknown options raise `badarg` per OTP.
  - **Direction (`in` / `out`).** `in` sets `DO_READ`, `out` sets `DO_WRITE`;
    neither defaults to bidirectional (`erl_bif_port.c` lines 991-1016). An
    `out`-only port does *not* read the child's stdout, so the owner receives
    no `{Port, {data, _}}` messages (DREAM lets the child's stdout inherit the
    VM's, matching the OS-level behaviour of a write-only port).
  - **Validated no-ops (single-scheduler model).** `overlapped_io` (Windows
    I/O-completion, off-Windows no-op like `hide`), `{parallelism, true|false}`
    (driver parallel-run hint; only `true`/`false` accepted), and
    `{busy_limits_msgq, disabled | {Low, High}}` are accepted and validated but
    carry no runtime effect. `{busy_limits_port, ...}` is active on the port
    write queue. Both watermark options use OTP's range and clamping rules.
  - **Mutually exclusive combinations.** `line`/`{line, _}` together with
    `{packet, N}` raises `badarg` (`erl_bif_port.c` line 1019:
    `linebuf && packet_bytes`), as does `stderr_to_stdout` combined with
    `nouse_stdio` (line 1020: `redir_stderr && !use_stdio`). Previously DREAM
    let the last of `line`/`packet` win silently and accepted the
    `stderr_to_stdout` + `nouse_stdio` pair.

### Child argument vector and descriptors

For `{spawn_executable, Path}`, `{arg0, Value}` sets the child's `argv[0]`
without changing the executable path. This is the option Elixir exposes as
`System.cmd(..., arg0: Value)`.

Spawned Unix ports use descriptors 0 and 1 by default. With `nouse_stdio`,
DREAM leaves those standard streams inherited and maps the port command and
data pipes to descriptors 3 and 4, matching OTP. Elixir's
`System.cmd(..., use_stdio: false)` can therefore interact with the terminal
directly while still receiving the child exit status through the port.

`stderr_to_stdout` duplicates both child descriptors onto one kernel pipe.
Stdout and stderr consequently keep their write order, pass through the same
packet or line framer, and produce one EOF after both descriptors close. Two
independent reader tasks cannot provide those guarantees.

Pipe EOF and process exit remain separate events. Without `exit_status`, DREAM
reports EOF or normal port exit as soon as the pipe closes and reaps the child
in a detached task. With `exit_status`, the pinned OTP implementation waits for
the child, reports its shell-style status (`128 + signal` for a signal), then
flushes any trailing `noeol` line units before EOF or normal port exit. A final
line flush still obeys the `{line, L}` cap. Line-mode input accounting counts
raw bytes, including stripped newline and CRLF delimiters.

### Child-spawn environment: the VM env table is the base

A spawned child's environment is built in two steps, matching OTP's port
driver (`erts/emulator/sys/unix/sys_drivers.c` `open_driver`):

1. **Base**: the VM-owned `EnvStore`, not
   the parent's C `environ`. `os:putenv/2` writes that table rather than the
   C environ (mutating `environ` from a multi-scheduler VM is unsound --
   `std::env::set_var` is `unsafe` in edition 2024). So `Port::spawn` calls
   `cmd.env_clear()` and re-seeds every `(key, value)` from the table
   snapshot captured explicitly by `PortTable`. The normal table is seeded
   from `std::env::vars_os()` when the VM is constructed, so a child sees that
   VM's initial host snapshot plus its later BIF mutations. Net effect:
   `os:putenv("K","V")` then `open_port({spawn, ...})`
   makes the child see `K=V` (the primary use case, e.g. `release_handler`).
2. **Overrides**: the per-port `{env, [{Key, Val}]}` / `{Key, false}` option
   is then applied on top of that base via `cmd.env` / `cmd.env_remove`,
   preserving OTP's merge-and-remove semantics.

See `docs/crates/dreamvm-bif-erlang.md` ("BEAM environment") for the env model
and the process-environment boundary. The crate depends on
`dreamvm-resources` (layer 5, downward) for `EnvStore`. Fd ports wrap existing
descriptors and create no child, so they do not carry an environment handle.
- `port_command/2,3`: async stdin write via `trap_io` /
  `BifReturn::Trap`. Both a port term and its registered atom name resolve to
  the same live port. The option form accepts only `force` and `nosuspend`:
  unknown or improper options become public `badarg`, `force` reports `notsup`
  because DREAM's current drivers do not advertise OTP's soft-busy flag, and
  `nosuspend` returns `false` rather than parking when the port is already
  busy. The raw `erts_internal` entry retains OTP's `badopt`, `badarg`, and
  `notsup` sentinel atoms for the Erlang wrapper.
- `port_close/1`: close the port and propagate the `normal` port-exit over the
  open-time owner<->port link. A trapping owner receives `{'EXIT', Port, normal}`
  (built by `ops::port_exit_message`); a non-trapping owner is unaffected (OTP
  silently absorbs a `normal` link-exit). The `{Port, closed}` ack is NOT sent
  here -- that belongs solely to the bang-op `Port ! {Owner, close}` form. The
  interp `port_close` arm (`dreamvm-interp::try_intercept_port`) gates on the
  owner's `trap_exit` and delivers via the existing `ProcessTable::deliver_send`
  path, mirroring the async EOF path's `Scheduler::deliver_port_exit_signal`
  (the synchronous BIF cannot reach the scheduler method, so it reuses the table
  send API -- interp-local, no `dreamvm-process`/`-sched` change).
- `port_connect/2`: transfer port ownership to a new Pid. Registered in BIF
  registry; delivery of `{Port, connected}` to old owner is caller-driven.
- `port_info/1`: returns
  `[{name,Charlist},{links,[]},{id,N},{connected,Pid},{input,0},{output,0},{os_pid,N}]`.
  `name` is a charlist (OTP `buf_to_intlist`), not a binary.
- `port_info/2`: returns `{Item, Value}` or `undefined`. Items: `connected`,
  `id`, `name` (charlist), `os_pid`, `links`, plus the `input`/`output`/`memory`/
  `queue_size`/`monitors`/`monitored_by`/`registered_name`/`parallelism`/
  `locking` keys (some stubbed -- see BEAM-compat deviations).
- Port message shapes: `{Port, {data, Data}}`, `{Port, eof}`, `{Port, closed}`,
  `{Port, {exit_status, N}}`.
- **Port data list/binary mode**: live ports retain
  `PortConfig::binary_mode`, and scheduler delivery uses it when converting
  `PortMessage::Data` into `{Port, {data, Data}}`. Default-mode ports deliver a
  proper byte list, matching OTP's charlist payload for
  `open_port({spawn, Cmd}, [exit_status])`; ports opened with `binary` keep
  delivering binaries. Pinned by `dreamvm-port`'
  `port_data_message_honours_default_list_mode` and `dreamvm-sched`'
  `port_stdout_default_mode_delivered_as_byte_list`.
- **Natural-child-EOF port-exit signal (v0.6-IN closed)**: a plain port (no
  `eof`, no `exit_status`) delivers the OTP-default port-exit signal to its
  owner on child EOF -- `{'EXIT', Port, normal}` to a trapping owner, silent
  unlink for a non-trapping owner. Implemented via `PortMessage::Exit(reason)`
  (reader task) routed through `Scheduler::deliver_port_exit_signal` reusing the
  existing exit-signal trap/consume semantics; the terminated port is removed
  via `PortTable::remove_port`. `exit_status` still fires first and does not
  replace the signal; the `eof` option still suppresses it.
- **`BangOpResult::Badsig` surfaced as a `badsig` exit (v0.6-IN closed)**: a
  malformed / non-owner bang-op message (`Port ! Msg` *and* `erlang:send(Port,
  Msg)` -- both share OTP's `do_send`) now delivers a `badsig` exit signal to
  the port's owner instead of being silently dropped. `Badsig` carries the
  `{port, owner}` identities; the interp routes it through
  `ProcessTable::deliver_port_badsig`, which mirrors `deliver_port_exit_signal`:
  `{'EXIT', Port, badsig}` to a trapping owner, a `badsig` kill otherwise. OTP
  authority: `io.c::send_badsig` (`erts_proc_sig_send_exit(&prt->common,
  prt->common.id, connected, am_badsig, ...)`); verified against OTP 29.0.1
  (`{exit_from_port_is_port, true, badsig}` for both `!` and `erlang:send/2`).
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
- **Per-VM I/O byte accounting (`dreamvm-resources::io_accounting`)**: feeds
  `erlang:statistics(io) -> {{input, BytesIn}, {output, BytesOut}}`.
  Each VM owns one typed `Arc<IoAccounting>` in `VmRegistries`; every sibling
  scheduler's `PortTable` shares it, while unrelated VMs receive distinct
  handles. Spawn and fd ports clone the handle into their reader tasks before
  those tasks leave the scheduler thread. Input is recorded after a data frame
  is successfully queued for delivery; output is recorded when `Port::write`
  accepts the command path, before its async OS write. Ram-file commands and
  replies update the same handle synchronously. `dreamvm-interp` reads this
  aggregate directly in the `statistics/1` handler; there is no process-global
  port counter. The two-VM/drop-recreate regression uses real `/bin/cat` and
  shell ports, and the fd-port test covers real owned pipes in both directions.
- **IP-tracer port driver (`ip_tracer`) -- observability O9**: the
  `dbg:trace_port(ip, ...)` backend that streams trace events to a REMOTE
  `dbg:trace_client(ip, Host, PortNo)`. `IpTracerPort` is built over either an
  already-connected socket (`new`, tests) or a bound TCP listener (`listen`,
  the live `dbg:trace_port(ip, {PortNo, QueueSize})` path); the listener case
  accepts the remote client lazily inside `flush` (mirroring
  `trace_ip_drv.c`'s listen-socket readiness) and buffers frames until then
  (OTP's `FILL_ALWAYS`). `local_port()` reports the bound port (the ephemeral
  `PortNo == 0` case's OS-assigned port, OTP's `$p` get-listen-port control).
  It owns a non-blocking socket to the client + a bounded drop-coalescing
  queue. `feed(term)`
  serializes the trace term via `dreamvm-etf` `term_to_binary` (full
  `0x83`-prefixed external format) and enqueues an `OP_BINARY` frame, or
  coalesces a drop when the queue is full; `flush()` drains queued frames to
  the socket with non-blocking writes (a stalled reader degrades to drops, not
  a blocked VM -- OTP's non-blocking driver semantics). OTP-exact wire framing
  (`lib/runtime_tools/c_src/trace_ip_drv.c`): a 5-byte header
  `[Op][Size:32 big-endian]` -- `Op == OP_BINARY (0)` with an external-term
  payload of `Size` bytes, or `Op == OP_DROP (1)` with `Size` = the consecutive
  dropped count and no payload. Drop coalescing increments a trailing drop
  frame's BE32 count in place (`enque_message`, `trace_ip_drv.c:689-713`). The
  framing helpers (`frame_binary`, `frame_drop`, `put_be32`) are pub + unit
  tested; the end-to-end `round_trip_decodes_as_dbg_trace_client_would` writes
  framed terms over a real loopback socket and decodes them with a reader
  mirroring `dbg.erl`'s `read_term/2` (`dbg.erl:2667-2693`), asserting both the
  binary-frame term equality and the coalesced `{drop, N}` count -- the
  BEAM-faithful wire differential.
- **IP-tracer port routing (`PortTable`) -- O9 core**: IP-tracer ports live in
  the table alongside OS ports (a separate backing map, shared `PortIdGenerator`
  so the ID spaces do not collide). `register_ip_tracer(IpTracerPort) -> ErlPort`
  issues the port the `{tracer, Port}` term names; `route_trace_to_ip_tracer(id,
  term)` is the port-tracer analogue of `ProcessTable::deliver_external` (frame
  + queue); `flush_ip_tracers()` is the post-slot socket drain (sibling to
  `drain_port_messages`; a hard socket error closes that tracer, OTP's
  `driver_failure`). The `{tracer, Port}` BIF acceptance (`erlang:trace(Pid,
  true, [{tracer, Port}])` no longer badargs) + the `Pid -> Port` side map live
  in `dreamvm-bif-erlang` (`VmRegistries::port_tracers`, `record_port_tracer` /
  `port_tracer_for`).
- **IP-tracer `open_port` recognition (`ops`) -- O9 live wiring**: `open_port`
  recognises the `{spawn, "trace_ip_drv P Q F"}` command form -- the exact
  string `dbg:trace_port(ip, {PortNo, QueueSize})` builds (`dbg.erl:1339`),
  parsed the way `trace_ip_drv.c`'s `sscanf` parses it -- and binds a
  listener-backed `IpTracerPort` via `register_ip_tracer` instead of forking a
  shell (there is no `trace_ip_drv` executable; the driver is in-VM). A normal
  `{spawn, Cmd}` is unaffected. `ip_tracer_local_port(id)` on `PortTable`
  exposes the bound port for the ephemeral case. The full live path
  (`open_port` recognition -> the scheduler emit-routing fork -> the post-slot
  `route_trace_to_ip_tracer` + `flush_ip_tracers` drain) is pinned end-to-end
  by `dreamvm-sched`'s `ip_tracer_live_oracle.rs`: a real `TRACE_SEND` worker's
  `{trace, From, send, Msg, To}` event is framed + streamed to a loopback
  client decoding the OTP wire format. The emit-routing seam (a thread-local
  drained by the scheduler) lives in `dreamvm-bif-erlang`
  (`route_trace_event` / `drain_pending_ip_traces`) so L6 takes no
  `dreamvm-port` dependency.

- **`ram_file_drv` port driver (`ram_file`)**: the in-memory file device
  behind `file:open(Bin, [ram, ...])`, `ram_file:open/2`, and
  `erl_tar:extract({binary, _}, ...)` (the release-extraction path used by
  `rebar3` / `mix` and `escript` archives). OTP's `ram_file`
  (`lib/kernel/src/ram_file.erl`) opens this via
  `open_port({spawn, "ram_file_drv"}, Opts)` and drives it with a binary
  command protocol over `port_command/2`, receiving each reply as a
  `{Port, {data, Reply}}` message. There is no `ram_file_drv` executable -- it
  is a linked-in driver -- so DREAM emulates it in-VM exactly like the IP
  tracer: `open_port` recognises the `{spawn, "ram_file_drv"}` name
  (`is_ram_file_drv`) and creates a `RamFilePort` (`register_ram_file`) instead
  of forking a shell. `port_command/2` runs the command synchronously against an
  in-memory byte buffer (`RamFilePort::command`) and queues a reply; the
  scheduler's `drain_port_messages` delivers it. The wire protocol mirrors
  `erts/emulator/beam/drivers/common/ram_file_drv.c` (op codes `RAM_FILE_OPEN`
  / `READ` / `LSEEK` / `WRITE` / `PREAD` / `PWRITE` / `TRUNCATE` / `GET` /
  `SIZE`, reply codes `OK` / `ERROR` / `DATA` / `NUMBER`). A subtlety pinned by
  probing real OTP: even in `binary` mode the reply is an improper list with a
  binary tail for data replies (`[2, S0..S3 | <<Data>>]`) and a flat list for
  number / ok / error replies, because `ram_file.erl`'s `get_response/1`
  matches a `[Response | Rest]` list head regardless of mode. Pinned end-to-end
  by `dreamvm-cli`'s `dream_ram_file_tar_diff.rs` (ram_file read / write paths +
  `erl_tar:extract({binary, _})`, all byte-differential against OTP-29) and by
  `dreamvm-port`'s `ram_file` unit tests (the exact OTP-probed wire shapes).
  Before this driver existed, opening it fell through to the OS-spawn path
  (`ram_file_drv: command not found`) and the caller hung forever.

## Out of scope

### Out of domain

- **User-loaded linked-in drivers (`erl_ddll`).** Loading arbitrary `.so`
  drivers at runtime is deprecated upstream and never ships in DREAM. (OTP's
  *built-in* linked-in drivers that BEAM code depends on -- `trace_ip_drv`,
  `ram_file_drv` -- are emulated in-VM, above; this exclusion is about the
  dynamic-load mechanism, not the built-ins.)
- **`port_control/3`.** Deprecated upstream.
- **UDP / TCP socket ports.** `inet_drv` is separate; defers to networking
  stack work (v0.4+).

### Deferred (with engineering reason)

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
- [x] `{packet, N}` framing: `PacketMode` enum (Raw/N1/N2/N4/Line(L)) in
  `PortConfig`; applied by stdout reader task. Line mode delivers
  `{eol | noeol, Line}`-wrapped data with `{line, L}` length-capping.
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

- Unit tests across the port_id, port, table, ops, and dispatch modules: spawn `echo`
  and `cat`, write/read, close, connect, info query (including `connected` key
  and `name`-as-charlist), message shape, iodata flattening, owner-exit cleanup,
  spawn shell-mode, packet mode framing across merged stdout/stderr writes,
  ordered `stderr_to_stdout` line framing, raw line-input accounting, signalled
  child status, `arg0`, fd 3/4 communication, `{args, [...]}` badarg for spawn
  mode, plus the natural-EOF port-exit trio: `Exit(Normal)`
  emitted without options, `eof` option suppresses the exit signal, and
  `exit_status` is followed by (not replaced by) the exit signal.
- **3 integration / oracle tests** (tests/oracle.rs): oracle shape tests +
  `integration_cat_echo` (spawn /bin/cat, write "line\n", read back via
  `drain_port_messages`).
- **Differential oracle**: 8 entries verifying `{Port, {data, Bin}}`,
  `{Port, closed}`, `connected` key shape, and spawn-shell delivery against
  OTP 29.0.1.

## Runtime stance

Async (tokio). Layer-7 crate. Tokio runtime handle injected at call site (not
pulled from a global). Per ADR 0002, async I/O lands at this layer and above.

## Dependencies

- `dreamvm-term` (path dep) -- `Term`, `Port` wrapper type.
- `dreamvm-etf` (path dep, L5) -- `term_to_binary`: the IP-tracer port driver
  serializes each trace term to the `0x83`-prefixed external format the OTP
  IP-tracer wire framing carries (and the round-trip test's `binary_to_term`
  decode side). Downward edge (L5 < L7); `check-layers` green.
- `dreamvm-bif-inet` (path dep) -- `trap_io`: `Port::write` routes the async
  stdin write through it so the caller parks until the write completes.
- `dreamvm-mailbox` (path dep) -- declared for completeness; message delivery
  is caller-driven (scheduler deposits via `drain_port_messages`).
- `dreamvm-process` (path dep) -- declared for completeness; owner-exit hook
  is via `close_ports_for_owner` (no direct process-struct mutation).
- `dreamvm-atom-table` (path dep) -- atom interning for BIF helper functions.
- `dreamvm-error` (path dep) -- `Exception::badarg_no_interner()`, `BifReturn`.
- `erly-symbols` (workspace dep) -- `erly_symbols::Port` / `Pid` identity types.
- `tokio = "1"` (per-crate Cargo.toml; the erly family uses tokio "1", kept
  consistent).
- `command-fds` and `rustix` (Unix) -- safe anonymous-pipe creation and child
  descriptor mapping for `nouse_stdio` and fd-level stderr merging.
- Dev-dependencies: `dreamvm-resources`, `dreamvm-test-harness`, `serde`,
  `toml` (oracle harness).

## Open questions

None outstanding. Port BIF dispatch goes through `try_intercept_port`
(the `#[bif]` macro context extension was not needed), and `stderr_to_stdout`
now merges child stderr into the port data stream (see "Implemented").

## BEAM-compat deviations

Known divergences from C BEAM semantics. Each entry records the deviation,
the engineering reason for deferral, and the milestone target.

- **Non-Unix child descriptor options.** The verified `arg0`, `nouse_stdio`,
  and fd-level `stderr_to_stdout` implementation is currently Unix-only.
  Other targets reject `arg0` and `nouse_stdio`; their stderr fallback does
  not provide an fd-level merge. Completing this needs a target-native child
  handle implementation and a matching OTP/Elixir oracle on that target.

- **Explicit close lifecycle.** OTP's Unix spawn driver closes the command and
  data descriptors without promising to kill the OS child. DREAM currently
  kills a non-reading child during explicit cleanup, but a reading port's task
  owns the child and data pipe, so close only drops the command pipe. The
  ownership needs refactoring so both port-side descriptors close consistently
  while the child remains governed by descriptor semantics.

- ~~**`{Port, eof}` only delivered when `eof` option is set; no exit-signal
  without option.**~~ RESOLVED. Both halves are now OTP-faithful. Without the
  `eof` option, a natural child EOF delivers a port-exit *signal* to the owner:
  the reader task emits `PortMessage::Exit(ExitReason::Normal)`, and the
  scheduler drain (`run_loop/drain.rs::deliver_port_exit_signal`) routes it
  exactly like a process exit signal -- `{'EXIT', Port, normal}` to a trapping
  owner, silently consumed for a non-trapping owner (reason `normal`). The
  terminated port is removed from the table (`PortTable::remove_port`, OTP
  `terminate_port`). The exit signal fires regardless of the `exit_status`
  option, which only *adds* the `{Port, {exit_status, N}}` message ahead of the
  signal (OTP probe 29.0.1; matches Case 3/4 below). The `eof` (soft-eof)
  option suppresses the exit signal and delivers `{Port, eof}` instead (OTP:
  `driver_failure_term` with the `SOFT_EOF` state flag). OTP source:
  `erts/emulator/beam/io.c` `driver_failure_eof` -> `driver_failure_term(ix,
  NIL, 1)` -> `erts_deliver_port_exit(prt, prt->common.id, am_normal, 0, 0)`.

  OTP 29.0.1 probe matrix (`exit_status` x `trap_exit` x `eof` -> owner sees):
  | exit_status | eof | trapping owner          | non-trapping owner       |
  | ----------- | --- | ----------------------- | ------------------------ |
  | no          | no  | `{'EXIT',Port,normal}`  | (silent; owner survives) |
  | yes         | no  | `{Port,{exit_status,N}}` then `{'EXIT',Port,normal}` | `{Port,{exit_status,N}}` then silent |
  | no          | yes | `{Port,eof}` (port may stay open) | `{Port,eof}` |
  | yes         | yes | `{Port,{exit_status,N}}` then `{Port,eof}` | same |

- **`{connect, Pid}` option in `port_command/2`.** Not implemented. OTP supports
  `port_command(Port, {command, {connect, Pid}})` as a command-form of ownership
  transfer. The standalone `port_connect/2` BIF is implemented; the command form
  is deferred as no v0.6 consumer requires it yet.

- **`port_info` `input` / `output` byte counters stubbed at 0.** OTP returns
  `prt->bytes_in` / `prt->bytes_out` (`erts/emulator/beam/erl_bif_info.c`,
  `am_input` / `am_output` branches). DREAM does not yet instrument per-port
  byte counters, so `erlang:port_info(Port, input)` and `(Port, output)` always
  return `0`. The shape (`{input, N}` / `{output, N}`) is correct; only the
  value is a stub. Wiring real counters requires threading byte accounting
  through the stdin-write and stdout-reader paths -- tracked in backlog. The
  `memory`, `queue_size`, `monitors`, `monitored_by`, `parallelism`, and
  `locking` keys are similarly stubbed with OTP-faithful shapes.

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
