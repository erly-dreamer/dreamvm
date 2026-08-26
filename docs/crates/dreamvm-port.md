# `dreamvm-port`

Layer: 7

## Purpose

`dreamvm-port` implements Erlang ports: the BEAM boundary for child processes,
inherited file descriptors, and linked-in drivers. It owns the VM-local port
table, child I/O, port option parsing, port messages, ownership changes, and the
port operations reached through the interpreter.

The crate covers these public Erlang operations:

- `open_port/2` for `{spawn, Command}`, `{spawn_executable, Path}`, and
  `{fd, Input, Output}`;
- `port_command/2,3`, `port_close/1`, and `port_connect/2`;
- `port_info/1,2`, `port_control/3`, and the port data slot used by
  `port_set_data/2` and `port_get_data/1`; and
- the `Port ! Message` command, close, and connect protocol.

Port BIF calls need a mutable VM-owned table and, for I/O, the current Tokio
runtime. The interpreter therefore routes them through its scheduler-aware port
intercept. In the default composition, `BIF_REGISTRY` keeps the core MFAs
visible to the aggregate resolver; its context-free function pointers are
defensive stubs rather than the live dispatch path. Those registrations carry
cold `RuntimeIntercept` cost-owner metadata; live port accounting does not read
the metadata or borrow a charge from the fallback descriptor. The selected
term-kernel composition uses the lexical BIF inventory and does not expose the
legacy `BifFn` registry. Its live calls still use the same scheduler-aware
intercept.

Classic and modern network sockets belong to
[`dreamvm-bif-inet`](dreamvm-bif-inet.md). This crate only owns the generic port
mechanism and the linked-in drivers described below.

## Runtime model

Each scheduler owns a `PortTable` and mutates it without a lock. Sibling tables
share a `PortIdGenerator`, so every port receives a VM-wide unique numeric key
without putting ordinary table access behind a global mutex. The table retains
port IDs, owners, and monitor references as `dreamvm_term` wrappers rather than
canonical `erly_symbols` values.

Each table also receives the VM's `VmIdentityDomain` at construction. This is
the same handle held by ProcessState, the resident Store, and scheduler views. Public
table operations that can route, mutate, close, inspect, or transfer a port
take `dreamvm_term::Port`, `Pid`, or `Ref` wrappers and validate that they belong
to this domain before deriving a compact map key. An external identity, or an
internal identity from another VM with the same visible number, is rejected
without mutating the table. Canonical `erly_symbols` projection is reserved for
wire, display, and other explicit BEAM-facing boundaries. This also means a
retained local identity follows distribution activation instead of becoming a
stale `nonode@nohost` snapshot.

Port message builders consume the retained DREAM wrappers directly. They do
not rebuild local authority from a canonical node name and numeric ID.

An OS-backed port contains the child or inherited streams and a channel from
its reader task. The scheduler drains pending `PortMessage` values and turns
them into ordinary BEAM messages or exit signals. Reader tasks notify the
scheduler when data arrives, so an idle VM wakes without waiting for a timer.
The same table also owns:

- the per-port opaque term used by `port_set_data/2`;
- whether each port's owner still holds the link `open_port` created;
- VM-local environment and I/O-accounting handles;
- the configured `+Q` port limit;
- output-queue busy state and pending `system_monitor` events; and
- in-VM IP tracer and RAM-file driver instances.

`port_command/2` never blocks a scheduler thread on an OS write. It returns a
trapped future while the calling BEAM process is parked. Output queue
watermarks implement OTP-style busy-port backpressure; `nosuspend` reports
`false` instead of parking when a port is already busy. `force` returns
`notsup` because DREAM's current drivers do not advertise the corresponding
OTP capability. Under the selected term kernel, the future carries only a
plain success or error value. The resumed process builds the corresponding
`true` or `error` atom under its destination-scoped term authority. Worker
death keeps the shared I/O trap's `{error, closed}` result.

A command's busy state is decided by exactly ONE read of the port's busy flag,
taken before the command's iodata is framed and carried to every consumer: the
sender's suspend decision, the `system_monitor` `busy_port` record, and the
enqueue. The flag is cleared from write futures on the Tokio reactor, so
independent reads separated by real work can disagree. `Port::write` reports
that read back as `PortWrite::suspended`, which is OTP's `ERTS_PORT_OP_BUSY`
answer for the command.

A send reaches the port path through one resolver, shared by the `send` opcode
and the `erlang:send/2,3` intercept, because OTP reaches its `port_common`
branch from both: directly for a port target, and via `whereis` for an atom
target that names a port rather than a process. That is also the point the
sender-side `send` trace event is built from, since OTP reports a process name
as the atom the caller wrote and a port name as the port.

`Port ! {Owner, {command, Data}}` and `erlang:send/2,3` to a port distinguish
the two answers the way `do_send` does. A command an idle port accepts returns
at once and its write completes on its own task, matching OTP's
`ERTS_PORT_OP_DONE`. A command that finds the port busy suspends its sender
until the port drains below its low watermark, so a flooding writer feels the
back-pressure rather than running ahead of the port. `port_command/2` parks its
caller on both answers, because its OTP counterpart blocks on both the busy and
the scheduled result.

The park is on the write DREAM already accepted, which is the shape of OTP's
other busy answer (`ERTS_PORT_OP_BUSY_SCHEDULED`: the message was sent, the
sender yields and returns) rather than of `ERTS_PORT_OP_BUSY` (nothing was sent,
the sender yields and the send re-runs from the top). One observable follows
from that choice: a `send`-traced writer emits one event per command here and
one per ATTEMPT on OTP, because OTP's re-run reaches `trace_send` again. The
difference is registered as a parity gap rather than papered over with a second
emit, which would report a send that was never re-attempted.

The command path flattens iodata with an explicit heap work stack, so long
charlists and deeply nested lists do not consume one native stack frame per
cons cell. It accepts binaries as roots, list elements, or improper tails and
accepts byte integers only as list elements, matching OTP's iodata grammar.
The path then moves that buffer into the port writer. Raw and line modes retain
the allocation unchanged. Packet modes prepend the length header within the
same vector, growing it only when the flattened buffer has no spare capacity.

When an owner exits, the scheduler closes its ports and releases registrations
and port data. Explicit close propagates the normal link exit and releases the
port-side data descriptor before the command descriptor. It does not kill the
child; an asynchronous waiter reaps the process after it exits.

A dying port hands every `erlang:monitor(port, _)` watching it to a
pending-delivery queue, tagged with the reason that death carries: `normal` for
an explicit `port_close/1` and for a natural child EOF, and the owner's own exit
reason when the port dies with its owner. A child's nonzero exit status is not a
monitor reason; it rides its own `{Port, {exit_status, N}}` message to the owner.
The selected term-kernel composition retains that reason as one immutable
`OwnedTerm` and clones its ownership into FIFO monitor envelopes. It neither
retains the exiting process's word nor converts through the default
`OffHeapTerm` carrier. The default feature composition keeps the existing
public `Term` input and `OffHeapTerm` queue ABI.
The scheduler drains the queue at run-loop entry and again in the slot epilogue,
so a DOWN never waits on an unrelated process happening to be scheduled, and a
watcher of both an owner and its port sees the owner's process DOWN first.
`demonitor/2` with `flush` sweeps that queue as well as the mailbox: a port death
moves the DOWN out of the monitor set and into the queue in one step, so a flush
landing in that window would otherwise find nothing to discard.

## Child process ports

`{spawn, Command}` runs the command through `/bin/sh -c`, preserving shell
syntax. `{spawn_executable, Path}` executes the path directly and accepts an
explicit argument vector. The supported option set includes:

- `{args, Strings}`, `{arg0, String}`, `{cd, Directory}`, and
  `{env, [{Name, Value | false}]}`;
- `binary`, `eof`, `exit_status`, `stream`, `in`, and `out`;
- `{packet, 1 | 2 | 4}`, `line`, and `{line, Maximum}`;
- `use_stdio`, `nouse_stdio`, and `stderr_to_stdout`;
- `{busy_limits_port, Limits}` and `{busy_limits_msgq, Limits}`, where
  `Limits` is the atom `disabled` or a `{Low, High}` pair of integers in
  `[1, 16#FFFFFFFFFFFFFFFE]`, the whole machine-word band OTP accepts, so
  most legal watermarks are bignums rather than small integers. A `Low`
  above `High` is clamped down to `High` rather than refused; and
- the validated platform or driver hints `hide`, `overlapped_io`, and
  `{parallelism, true | false}`.

Invalid options and invalid combinations raise `badarg`. In particular, line
and packet framing are mutually exclusive, as are `stderr_to_stdout` and
`nouse_stdio`.

Data is a byte list by default and a binary with the `binary` option. Packet
mode removes its big-endian length prefix and delivers one message per frame.
Line mode uses `{eol, Line}` and `{noeol, Line}` units, including bounded chunks
for an overlong line and a final `noeol` unit for a partial line at EOF.

The VM-owned environment is the child's base environment. `os:putenv/2`
therefore affects later children without mutating the host process environment,
and the port's `{env, ...}` entries then set or remove individual values. VM I/O
accounting records bytes accepted for output and data queued for delivery, which
feeds `erlang:statistics(io)`.

On Unix, `nouse_stdio` leaves descriptors 0 and 1 inherited and maps the port
command and data pipes to descriptors 3 and 4. `stderr_to_stdout` duplicates
both child outputs onto one kernel pipe, preserving their write order and one
framing stream. The Unix implementation also supports a distinct `argv[0]`.

Pipe EOF and child exit are separate events. With `exit_status`, the owner
receives `{Port, {exit_status, Status}}`; signalled children use the shell-style
`128 + signal` value. With `eof`, pipe closure produces `{Port, eof}`. Without
`eof`, natural termination produces a normal port exit signal, observed as
`{'EXIT', Port, normal}` by a trapping owner and silently consumed by a
non-trapping owner.

## Inherited descriptors and linked-in drivers

`open_port({fd, Input, Output}, Options)` wraps existing descriptors without
spawning a child. It uses the same reader, framing, delivery, wakeup, and
accounting machinery as child process ports.

Two OTP linked-in drivers have native DREAM implementations:

- `ram_file_drv` backs `file:open(Binary, [ram, ...])`, `ram_file`, and
  in-memory `erl_tar` extraction. It implements OTP's binary command protocol
  over a VM-owned byte buffer and returns the same list or improper-list reply
  shapes expected by `ram_file.erl`.
- `trace_ip_drv` backs `dbg:trace_port(ip, ...)`. It accepts a trace client over
  TCP and writes OTP's five-byte IP-tracer frames. Its bounded queue coalesces
  drops, survives partial nonblocking writes, and does not stall the scheduler
  when a client is slow. Each binary queue record owns one framed buffer: the
  driver prepends the header in place to the ETF encoder's owned output rather
  than retaining separate payload and wire copies.

Both drivers use ordinary port identities, ownership, introspection, control,
close, and owner-exit cleanup even though they do not own OS child processes.

`ram_file.erl` emits a complete four-byte size word for every read command.
Raw `port_command/2` callers can bypass that wrapper. DREAM checks read
permission first, then rejects a readable command whose size word is truncated
with the raw driver reply `[1 | "einval"]`; it does not expose buffer data or
move the cursor. Bytes after the first complete size word are ignored. This is
a DREAM resilience contract for malformed raw bytes, not an OTP parity claim:
OTP's C driver reads four bytes without first proving they were supplied, so
the truncated case has no defined oracle result.

Positional RAM-file commands decode their four-byte position as a signed
32-bit integer, as OTP's driver does. `-1` and `i32::MIN` therefore return the
flat raw error reply `[1 | "einval"]` before permission checks, conversion to
an in-memory index, allocation, or mutation. Zero through `i32::MAX` remain
valid positions; scalar and vector `ram_file:pread` / `pwrite` calls inherit
the same driver validation and their OTP wrapper-specific error envelopes.

## Compatibility limits

- Non-Unix targets do not yet have verified equivalents for `arg0`, descriptor
  3/4 communication, or descriptor-level stderr merging. They need
  target-native child-handle implementations and matching OTP or Elixir
  differentials.
- DREAM models one port link: the owner-to-port link `open_port` establishes.
  `erlang:unlink(Port)` removes it, and a port's exit then reaches nobody.
  `erlang:link(Port)` from any process, including the owner re-linking after an
  unlink, is not modelled and still raises `badarg`; OTP accepts it and adds a
  further linked pid.
- `port_info` reports live ownership, registration, byte, OS pid, and queue
  data. `memory` is an explicit estimate because DREAM does not use OTP's port
  allocation layout. `monitored_by` reports the processes currently monitoring
  a port; `monitors` remains empty because DREAM ports do not initiate driver
  monitors. `parallelism` and `locking` describe DREAM's scheduler-owned driver
  model rather than OTP driver flags.
- User-loaded native drivers through `erl_ddll` are outside DREAM's safe Rust
  runtime. DREAM implements required built-in drivers directly; it does not
  load arbitrary driver shared libraries into the VM process.

A pipe-throughput benchmark and broader byte-exact child I/O differential are
still worthwhile. They should use hermetic child fixtures and compare the
current implementation with the pinned OTP release rather than preserving old
milestone thresholds.

## Testing

Unit tests cover option parsing, framing, line buffering, busy watermarks,
child arguments and environment, descriptor modes, ownership, port data,
message and exit semantics, I/O accounting, linked-in driver protocols, and
IP-tracer partial-write behavior.

The crate integration tests exercise a real child process and the curated OTP
oracle. Higher-layer tests cover scheduler wakeup and delivery, tail-position
trap resumption, owner exit, tracing, `ram_file` and `erl_tar`, peer startup,
and application paths such as `mod_cgi`.

The implementation uses Tokio for asynchronous child I/O. Runtime handles and
VM resources are supplied by the caller; the crate does not choose a global
executor or process-global port table.
