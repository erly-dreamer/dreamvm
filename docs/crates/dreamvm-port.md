# dreamvm-port

Status: not started
Milestone: v0.3
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

DREAM's implementation of the Erlang Port driver mechanism: the bridge between
BEAM processes and OS-level resources (OS processes, pipes, sockets). Implements
the `open_port/2` BIF and the port command/response protocol, using tokio for
async I/O. At v0.3 the concrete port backend is an OS-process + pipe wrapper:
`open_port({spawn, Cmd}, Opts)` forks a child process, connects stdin/stdout/stderr
via OS pipes, and wraps them in a tokio `AsyncRead` / `AsyncWrite` pair. Port
messages (data in, data out, exit signals) flow between the BEAM process mailbox
and the tokio task via `dreamvm-mailbox` and `dreamvm-sched`.

### Design background

OTP's port system (`erts/emulator/beam/io.c`, `erl_port.c`) multiplexes OS-level
I/O via a driver interface. DREAM's v0.3 target is narrower: the
`{spawn, Cmd}` and `{spawn_executable, Path}` port types used by the Phoenix
build tooling and Mix tasks. The full driver interface (linked-in drivers, NIF
resource ports) is deferred. The tokio async model maps naturally to BEAM's
port-driver callback model: I/O completion callbacks become tokio task wakeups
that deposit messages into the owning process's mailbox.

## Scope

- `open_port/2` for `{spawn, Cmd}` and `{spawn_executable, Path}` port types.
- Port command protocol: `port_command/2`, `port_close/1`, `port_info/1-2`.
- stdin/stdout pipe I/O via tokio `AsyncRead` / `AsyncWrite`.
- Port messages: `{Port, {data, Data}}`, `{Port, eof}`, `{Port, {exit_status, N}}`.
- Port ownership: one owner process; owner exit closes the port.
- Exit status propagation to the owning process mailbox.
- Differential oracle entries for port BIFs (ADR 0008; constrained -- OTP
  port behavior is environment-dependent; oracle covers return shapes only).

## Out of scope

### Out of domain

- **Linked-in drivers.** NIF-style compiled C drivers loaded at runtime; not a
  v0.3 concern and require the multi-tenant security model (v0.5+).
- **UDP / TCP socket ports.** `gen_tcp` and `gen_udp` use the `inet_drv`; this is
  separate from spawn ports and defers to the networking stack work (v0.4+).

### Deferred (with engineering reason)

- **Binary-mode and packet-mode port options.** `{packet, N}` framing and
  `{mode, binary}` options. Deferred to v0.4. Engineering reason: the v0.3
  acceptance test (Phoenix startup via port for Mix) uses line mode; binary
  framing is not required until the networking stack is exercised.
- **Port ownership transfer.** The `{connect, Pid}` port option. Deferred to v0.4.
  Engineering reason: not required by any v0.3 consumer.

## Definition of done

- [ ] `open_port/2` for `{spawn, Cmd}` working end-to-end.
- [ ] stdin write, stdout read, exit-status propagation.
- [ ] `port_command/2`, `port_close/1`, `port_info/1-2` implemented.
- [ ] Owner-exit closes the OS child process cleanly.
- [ ] Oracle entries committed.
- [ ] Scope doc at `Status: ready` with release-readiness checklist clean.
- [ ] All workspace gates green.

## Performance budget

- **Port open**: dominated by OS fork/exec cost; DREAM overhead should be under
  100 microseconds (tokio task spawn + pipe setup).
- **Throughput**: IO-bound; benchmark I/O throughput against a `cat`-equivalent
  child on 1 MB of data.
- **Benchmarks**: criterion harness for pipe throughput.

## Test strategy

- **Constructed-input tests**: spawn a known child (`echo`, `cat`), write input,
  read output, verify exit status.
- **Real fixtures**: Phoenix build tooling invocations that use ports.
- **Differential oracle**: port BIF return shapes against pinned OTP; actual I/O
  behavior is environment-dependent and tested via constructed-input tests.

## Runtime stance

Async (tokio). Layer-7 crate; the tokio runtime is injected or referenced via the
`dreamvm-sched` integration point. Per ADR 0002, async I/O lands at this layer
and above; the port data structures themselves are sans-io.

## Dependencies (v0.3)

- `dreamvm-term` (path dep) -- `Term`, `Port` type.
- `dreamvm-mailbox` (path dep) -- deposit port messages into process mailbox.
- `dreamvm-process` (path dep) -- owner-exit hook.
- `dreamvm-sched` (path dep) -- tokio runtime handle / integration.
- `dreamvm-bif-traits` (path dep) -- `BifTable` + `#[bif]` dispatch.
- `dreamvm-bif-macro` (proc-macro, compile-time only) -- `#[bif]` attribute.
- `tokio` (workspace dep, features as needed) -- async I/O.

## Open questions

- Does DREAM define a `Port` identity type in `dreamvm-term`, or does it wrap
  an `erly-symbols` type? Per ADR 0004, identity types live once in erly. Check
  whether erly defines a port identity type or if `Port` is DREAM-local.
- How does the tokio task for a port integrate with the `dreamvm-sched` run loop?
  Options: shared tokio runtime, separate I/O thread. Resolve at B-chunk start.
