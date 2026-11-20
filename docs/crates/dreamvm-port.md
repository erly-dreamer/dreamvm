# dreamvm-port

Layer: 7

## Purpose

`dreamvm-port` implements Erlang ports for DREAM: OS child processes, inherited
file descriptors, stream/packet/line framing, and the built-in `ram_file_drv`
driver.

Classic and modern network sockets live in
[`dreamvm-bif-inet`](dreamvm-bif-inet.md). `dreamvm-port` owns generic OS port
execution and in-VM linked-in drivers over
[`dreamvm-core-actor`](dreamvm-core-actor.md) (`io_port_driver::PortTable`,
`PortId`, `PortCell`, `PortDelivery`, and `PidSlotDirectory`),
[`dreamvm-core-heap`](dreamvm-core-heap.md), and
[`dreamvm-core-word`](dreamvm-core-word.md).

## Public Surface and Runtime Model

- **`CorePortHost` and `CorePortErr` (`core_port_host`)**:
  - Opens `{spawn, Command}` (`/bin/sh -c`), `{spawn_executable, Path}` (direct
    exec with `args`, `arg0`, `cd`, `env`, `use_stdio` / `nouse_stdio` fd `3`/`4`
    mapping, and `stderr_to_stdout`), `{fd, In, Out}`, and `{spawn_driver, "ram_file_drv"}`.
  - Runs non-blocking OS pipe readers and writers that frame output (`stream`,
    `{packet, 1 | 2 | 4}`, and `line` / `{line, Max}`) and deliver `{Port, {data, ...}}`,
    `{Port, eof}`, `{Port, {exit_status, N}}`, `{Port, closed}`, and port exit
    signals directly into `PidSlotDirectory` as `SignalEnvelope`s.
  - Enforces `+Q` port ceilings, `busy_limits_port` hysteresis watermarks
    (`nosuspend` vs caller suspension/resumption), `port_command/2,3`,
    `port_control/3`, `port_close/1`, `port_connect/2`, `port_info/1,2`,
    `port_set_data/2` / `port_get_data/1`, port links/monitors, and the
    `Port ! Message` protocol.
- **`RamFilePort` (`ram_file`)**:
  - Implements OTP's in-memory `ram_file_drv` binary command protocol (`open`,
    `read`, `write`, `pread`, `pwrite`, `lseek`, `truncate`, `size`, `get`,
    `fsync`, and `advise`/`allocate`), returning the list and improper-list
    reply shapes expected by `lib/kernel/src/ram_file.erl`.
  - `prepare_command` reserves reply and buffer capacity before mutating flags,
    cursor, or file bytes.
- **`OsReadFraming` (`read_framing`)**:
  - Fallibly prepares raw, 1/2/4-byte big-endian packet, and CRLF-aware
    `{eol | noeol, Line}` framed chunks from incremental OS reads.
- **`errno_name` (`errno`)**:
  - Maps POSIX `errno` integers to OTP `erl_errno_id` lowercase atom names.

## Safety and Layering

`dreamvm-port` enforces `#![forbid(unsafe_code)]`, using `command-fds` and
`rustix` on Unix for safe descriptor mapping and `CLOEXEC` / `NONBLOCK` pipe
configuration. It depends downward on `dreamvm-core-word`, `dreamvm-core-heap`,
and `dreamvm-core-actor`.

## Verification

- Unit tests in `src/ram_file.rs` and `src/read_framing.rs` cover `ram_file_drv`
  wire commands, signed 32-bit offset validation, reservation rollback, and
  packet/line framing boundaries.
- `tests/core_port_e2e.rs` exercises live OS child processes, stdin/stdout
  framing, `exit_status`, `nouse_stdio` fd `3`/`4`, backpressure watermarks,
  owner-exit link/monitor teardown, and differential parity against the
  `mise.toml`-pinned OTP `erl`, alongside `tests/oracles/port_oracle.toml`.
