# dreamvm-port

Layer: 7

## Purpose

`dreamvm-port` implements Erlang ports for DREAM: OS child processes, inherited
file descriptors, stream/packet/line framing, and the built-in `ram_file_drv`,
`trace_ip_drv`, `trace_file_drv`, `tcp_inet` and `udp_inet` drivers.

The `socket` module's NIF lives in [`dreamvm-bif-inet`](dreamvm-bif-inet.md).
`dreamvm-port` owns generic OS port
execution and in-VM linked-in drivers over
[`dreamvm-core-actor`](dreamvm-core-actor.md) (`io_port_driver::PortTable`,
`PortId`, `PortCell`, `PortDelivery`, and `PidSlotDirectory`),
[`dreamvm-core-heap`](dreamvm-core-heap.md), and
[`dreamvm-core-word`](dreamvm-core-word.md).

## Public Surface and Runtime Model

- **`CorePortHost` and `CorePortErr` (`core_port_host`)**:
  - Opens `{spawn, Command}` (`/bin/sh -c`), `{spawn_executable, Path}` (direct
    exec with `args`, `arg0`, `cd`, `env`, `use_stdio` / `nouse_stdio` fd `3`/`4`
    mapping, and `stderr_to_stdout`), `{fd, In, Out}` (the VM's own descriptors,
    named `"In/Out"`; only `In = 0` and `Out = 1 | 2` are supported, since other
    descriptors cannot be taken without `unsafe`, and they raise `badarg` where OTP
    opens them), and the linked-in drivers
    `ram_file_drv`, `trace_ip_drv` and `trace_file_drv` by `{spawn, Command}` or
    `{spawn_driver, Name}`, and `tcp_inet` / `udp_inet` by `{spawn_driver, Name}`.
    A `{spawn, Command}` whose first word names a
    linked-in driver opens that driver; the port's `name` is the whole command.
    `{spawn_driver, Name}`
    for any other name raises `badarg` as `erts_open_driver` does for an unloaded name
    (`erts/emulator/beam/io.c`), and `{spawn, Name}` falls back to running `Name` as a
    command, as OTP does when no loaded driver matches. The in-memory port drivers in
    `dreamvm-core-actor` are test fixtures for the port table and are not reachable from
    `open_port/2`.
  - Runs non-blocking OS pipe readers and writers that frame output (`stream`,
    `{packet, 1 | 2 | 4}`, and `line` / `{line, Max}`) and deliver `{Port, {data, ...}}`,
    `{Port, eof}`, `{Port, {exit_status, N}}`, `{Port, closed}`, and port exit
    signals directly into `PidSlotDirectory` as `SignalEnvelope`s.
  - Closing a spawned port, by `port_close/1`, its owner's exit, or a driver
    failure, closes the pipes and leaves the child running, as the OTP spawn
    driver's `stop` does; a reaper thread collects it when it exits.
  - A child whose stdin pipe is full gets the rest of its output from a drain
    thread that waits for the pipe to become writable, the spawn driver's
    `ready_output`. The thread runs only while output is queued. Busy senders
    resume as the queue drains below the low watermark.
  - A command too long for its `{packet, N}` header fails the port with
    `einval`, after the busy check and the `'receive'` trace, as the spawn
    driver's `outputv` does.
  - Enforces `+Q` port ceilings, `busy_limits_port` hysteresis watermarks
    (`nosuspend` vs caller suspension/resumption), `port_command/2,3`,
    `port_control/3`, `port_close/1`, `port_connect/2`, `port_info/1,2`,
    `port_set_data/2` / `port_get_data/1`, port links/monitors, and the
    `Port ! Message` protocol. A command the driver fails while taking it (an
    `[in]`-only port's `ebadf`, `{packet, 1 | 2}` data its header cannot count,
    which fails with `einval` once a busy port admits it) still answers `true`.
- **`InetHost` (`inet`)**:
  - The classic `tcp_inet` and `udp_inet` drivers, written fresh from the pinned
    OTP's `inet_drv.c` and `prim_inet.erl`: `port_control` requests, options
    applied before OPEN, `FDOPEN` / `IGNOREFD`, connect, listen and accept
    (single and multi), passive and active receive with every packet type and
    `{deliver, term | port}`, the output queue with its watermarks, busy-send
    timeouts, and `inet_reply` / `inet_async` replies. SCTP (`sctp_inet`) is not
    provided.
  - SETOPTS stores typed descriptor options (`binary`, `deliver_port`,
    `ActiveMode`, `packet`, `exit_on_close`, `send_timeout_close`, and positive
    message-queue watermarks) rather than echoing unknown raw C driver words.
  - Received TCP bytes are held up to the size of OTP's receive buffer
    (`i_bufsz`): `buffer` bytes, or a passive receive's length, when the buffer
    starts empty; the length of a packet whose header has arrived; and
    `packet_size` once when one packet of unknown length fills the buffer. That
    size is the truncation length `packet_get_length` is given, so a line is cut
    at it and an HTTP line longer than it fails with `emsgsize` unless
    `packet_size` allows more. Every packet type is framed by
    `erly_etf::packet::parse_packet`, the shared sans-I/O parser behind
    `erlang:decode_packet/3`.
  - Growing that size reserves memory without touching it, as
    `tcp_expand_buffer` reallocates; a reservation that fails ends the receive
    with `emsgsize`, or `enomem` for a receive of a length, instead of
    aborting the VM. A read zero-fills at most 64 KiB or the size of what the
    buffer holds, whichever is more, so a declared length commits memory only
    as its bytes arrive and each byte is zero-filled once. A buffer larger than
    that is released when it empties, as `tcp_deliver` frees one.
  - A local address request follows `inet_set_address`: a path must leave a
    byte of `sun_path` for its NUL, while an abstract name may fill it.
    Addresses the kernel reports (the socket and peer names and a datagram's
    source) are read as raw `struct sockaddr` bytes through `dreamvm-bif-inet`
    and kept in the driver's own `Addr`, never in rustix's `SocketAddrUnix`,
    which panics on a path with no NUL. A reported local path ends at its first
    NUL within the reported length, as `inet_get_address` reads it, so a peer
    bound to a full 108-byte path by another program is named with all of it.
  - A command's caller tag is any external term and is echoed in
    `{inet_reply, S, Status, Tag}`. As `inet_drv.c` does, the port keeps the
    tag's bytes and decodes them when it replies (`ERL_DRV_EXT2TERM`), through
    `dreamvm-etf`'s `binary_to_term` decoder against the code server that
    `CorePortHost::new` is given: its node table, this node's name and creation,
    and its resource table. Bytes after the term are ignored; an empty tag or
    bytes that are not an external term get no reply. The decoded slab starts
    the reply message and the rest is laid out after it.
  - The drivers' messages are reported to `send` port tracers. A readiness
    event is one scheduled execution of the port, which `running_ports`
    tracers see as `{trace, Port, in, 0}` and `{trace, Port, out, 0}` around
    it; timer expiries and commands from processes are not reported as
    executions.
  - `TCP_REQ_SENDFILE` backs `file:sendfile/2,5` on a classic socket, through
    OTP's own `file.erl` and `prim_file:sendfile/8`. The port duplicates a host
    file's descriptor with `pidfd_getfd` or clones shared `Arc<[u8]>` bytes for
    an immutable bundled archive handle (`with_sendfile_source_lookup`), writes
    the output queued before the request, then streams the source with
    `sendfile(2)` or bounded nonblocking `send(2)` slices, selecting for writing
    when the socket would block or a `64 KiB` immutable quantum ends. Sends made
    meanwhile only queue. The connected process gets
    `{sendfile, S, {ok, Low, High}}` or `{sendfile, S, {error, Reason}}`. A port
    closed mid-transfer discards its queue instead of flushing it, and like OTP
    the byte statistics leave the file uncounted.
  - `{netns, Path}` creates the socket (and answers `GETIFADDRS`) on the calling
    thread inside that namespace, through `dreamvm_bif_inet::in_network_namespace`.
  - The service and interface requests (`GETSERVBYNAME`, `GETSERVBYPORT`,
    `GETIFLIST`, `IFGET`, `IFSET`, `GETIFADDRS`) back OTP's own `inet.erl`
    lookups. Their reply bytes come from `dreamvm_bif_inet::inet_drv_ctl`, which
    owns the host FFI; the driver answers `exbadport` for a closed port.
  - Readiness comes from one `poll(2)` thread that caches the registered port
    list and active descriptor table in reused scratch buffers, rebuilding only
    when registration or interest generations advance. Each driver selects
    explicitly, as `sock_select` does: it keeps the event mask and a
    registration per descriptor number, so a registration outlives an `FDOPEN`
    that replaces the socket and its readiness is served by whichever socket is
    then current.
  - Processes waiting in accept are monitored (`driver_monitor_process`): the
    VM's actor-exit hook calls `CorePortHost::on_process_exit`, which drops their
    waits.
- **`RamFilePort` (`ram_file`)**:
  - Implements OTP's in-memory `ram_file_drv` binary command protocol (`open`,
    `read`, `write`, `pread`, `pwrite`, `lseek`, `truncate`, `size`, `get`,
    `fsync`, and `advise`/`allocate`), returning the list and improper-list
    reply shapes expected by `lib/kernel/src/ram_file.erl`.
  - `prepare_command` reserves reply and buffer capacity before mutating flags,
    cursor, or file bytes.
- **`TraceIpDriver` (`trace_ip`)**:
  - Implements `runtime_tools`' `trace_ip_drv` (`dbg:trace_port(ip, Port)`). The
    start command is `"trace_ip_drv <Port> <QueueSize> <Flags>"`; the driver
    listens on TCP and sends each message written to the port to one client as
    `<<Op:8, Size:32, Term/binary>>`, with `Op` 1 reporting dropped messages. The
    bounded queue follows the C driver's ring and drop rule exactly, and
    `port_control(Port, $p, [])` returns `<<0, ListenPort:16>>` as a binary.
  - Invalid arguments, a flag above 3, a negative port or queue size, or a listen
    port another `trace_ip_drv` port holds make `open_port` raise `error:einval`.
  - The pinned OTP loads this driver through `erl_ddll`; DREAM links it in and
    `erl_ddll:load_driver/2` answers `{error, no_ddll_available}`, which `dbg`
    ignores before opening the port.
- **`TraceFileDriver` (`trace_file`)**:
  - Implements `runtime_tools`' `trace_file_drv` (`dbg:trace_port(file, _)`),
    linked in like `trace_ip_drv`. The start command is
    `"trace_file_drv n <Filename>"`, or `"trace_file_drv w <Size> <Cnt> <Time>
    <Tail> n <Filename>"` for a wrapping log, scanned as the C driver's
    `sscanf` does. Each message is written as `<<0, Size:32, Term/binary>>`
    through the C driver's 64 KiB buffer, which is written out when it fills,
    on `port_control(Port, $f, [])` (answering `[0]`), on a move to the next
    file, and on close.
  - A wrapping log counts its files through `0..=Cnt` at byte `Tail` of the
    name, moves on when the file reaches `Size` bytes or every `Time`
    milliseconds (a timer thread), and from the `Cnt`th move deletes the oldest
    file each time, as `wrap_file` does.
  - A failed write ends the port with the POSIX error. A failed timed move or
    flush ends it from another thread, since the table may hold the port's
    lock while it calls the driver.
  - An existing special file is refused with `einval`, where OTP opens it:
    the open runs in the calling process's turn, and a FIFO would block a
    scheduler thread.
- **`OsReadFraming` (`read_framing`)**:
  - Fallibly prepares raw, 1/2/4-byte big-endian packet, and CRLF-aware
    `{eol | noeol, Line}` framed chunks from incremental OS reads.
- **`errno_name` (`errno`)**:
  - Maps POSIX `errno` integers to OTP `erl_errno_id` lowercase atom names.
- **Sandboxed port policies (`CorePortPolicy`, `VirtualPortFactory`)**:
  - `CorePortHost::set_port_policy` restricts `open_port/2` inside sandboxed
    isolates (`CorePortPolicy::Sandboxed`), denying `{spawn, _}`,
    `{spawn_executable, _}`, `{fd, _, _}`, and host network/file drivers with
    `CorePortErr::CapabilityDenied` while routing explicit allowlisted virtual
    duplex port names through registered `VirtualPortFactory` handlers.

## Safety and Layering

`dreamvm-port` enforces `#![forbid(unsafe_code)]`, using `command-fds` and
`rustix` on Unix for safe descriptor mapping and `CLOEXEC` / `NONBLOCK` pipe
configuration. It depends downward on `dreamvm-core-word`, `dreamvm-core-heap`,
`dreamvm-etf`, `dreamvm-core-code` (the code server whose tables caller tags
decode against) and `dreamvm-core-actor`.

## Verification

- Unit tests in `src/ram_file.rs` and `src/read_framing.rs` cover `ram_file_drv`
  wire commands, signed 32-bit offset validation, reservation rollback, and
  packet/line framing boundaries.
- `dream_ram_file_diff` and `dream_trace_ip_drv_diff` in `dreamvm-cli` compare both
  linked-in drivers with the pinned OTP, including the raw `port_command/2`
  protocol and the trace frames. `dream_trace_builtin_module_diff` reads
  `trace_file_drv` output back through `dbg:trace_client/3`, plain and wrapping,
  and checks event order for a tracer on another scheduler. Unit tests in
  `src/trace_file.rs` cover the start command scan, the file counter and the
  wrap ring. The pinned `ram_file_drv` has no compress,
  uncompress or uuencode commands (they are commented out in the C source).
- `tests/core_port_e2e.rs` exercises live OS child processes, stdin/stdout
  framing, `exit_status`, `nouse_stdio` fd `3`/`4`, backpressure watermarks,
  owner-exit link/monitor teardown, and differential parity against the
  `mise.toml`-pinned OTP `erl`, alongside `tests/oracles/port_oracle.toml`.
- Unit tests in `src/inet` cover packet framing over a byte buffer, the
  receive buffer bound, large packets and a huge declared length read over a
  real socket pair, the output queue over a real nonblocking socket pair
  (partial writes, watermarks, busy and unbusy, `send_timeout` and
  `send_timeout_close`), the delayed close flags, the SETOPTS / GETOPTS codecs
  and the address codecs. `src/inet/testing.rs` gives them a host and context
  without a VM and prints the messages a call queued.
- The classic inet drivers are compared with the pinned OTP by
  `dream_inet_header_packet_diff` (`cdr`, `fcgi`, `sunrm` and `tpkt` through
  `decode_packet/3` and sockets, and the receive buffer bound),
  `dream_inet_large_packet_diff` (large packets and receive lengths arriving in
  pieces, a huge declared length, and a length past the `int` range),
  `dream_inet_send_queue_diff` (blocked sends, `send_timeout`, ordered
  delivery through partial writes),
  `dream_classic_driver_diff`, `dream_inet_socket_opts_diff` (its
  `udp_raw_caller_tags` case sends atom, tuple, float, bignum, map, bit string
  and fun tags), `dream_inet_close_recv_diff`, `dream_inet_udp_ancillary_diff`,
  `dream_inet_udp_active_passive_diff` and `dream_file_sendfile_diff` in
  `dreamvm-cli`, and by the OTP corpus's `gen_tcp_*`, `gen_udp_SUITE` and
  `inet_SUITE` runs.
