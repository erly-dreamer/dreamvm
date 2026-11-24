# `dreamvm-bif-io`

Layer: 7 (`13` in `crates/xtask/src/check_layers.rs`)

## Purpose

`dreamvm-bif-io` consolidates DREAM's OS I/O, filesystem, networking, system
monitoring, and Erlang port BIF/driver capabilities behind granular opt-in
features (`default = ["fs", "net", "os-mon", "ports"]`):

- **`fs` (`src/fs/`)**: native `prim_file`, `erl_prim_loader`, and
  `file:native_name_encoding/0` (`CoreFileRegistry`, `BoundedMemFs`,
  `CoreVfsPolicy`, embedded archive virtual reads, `+fnu`/`+fnl`/`+fna`
  filename encoding, POSIX `errno` mapping, and `adopt_fd`).
- **`net` (`src/net/`)**: native `prim_socket`, `prim_net`, `inet` resolver
  configuration, and classic `inet_drv_ctl` query replies (`CoreSocketRegistry`,
  `CoreNetPolicy`, per-socket request queues, packet framing, ancillary
  controls, and `raw_sockopt`/`net_nif`).
- **`os-mon` (`src/os_mon/`)**: Linux `/proc` and `statvfs(2)` readers and
  portable `erly_etf::Term` shapers backing OTP's `cpu_sup`, `memsup`,
  `disksup`, and `os_mon:init/1` / `os_mon:stop/1` (see
  [OS monitoring](../design/otp-surface/os-mon.md)).
- **`ports` (`src/port/`, implies `net`)**: Erlang ports for OS child
  processes (`{spawn, Command}`, `{spawn_executable, Path}`), inherited stdio
  descriptors (`{fd, 0, 1 | 2}`), sandbox policies (`CorePortPolicy`,
  `VirtualPortFactory`), linked-in `ram_file_drv`, `trace_ip_drv`, and
  `trace_file_drv` drivers, and classic `tcp_inet`/`udp_inet` drivers
  (`InetHost`) over `dreamvm-core-actor`'s `PortTable`.

Assembled VMs attach per-VM `CoreFileRegistry`, `CoreSocketRegistry`, and
`CorePortHost` instances onto scheduler/BIF contexts and retain static BIF
registrations via `dreamvm_bif_io::core_bif_link_anchor()`.

## Architecture and compatibility notes

- **`fs` (`src/fs/core_file.rs`, `#![forbid(unsafe_code)]`)**: validates NUL
  bytes (`{error, badarg}`), enforces controlling-process ownership, tracks
  per-isolate `CoreVfsPolicy` (`Disabled`, `BoundedMemFs`, `PreopenDir`), and
  exposes `duplicate_sendfile_source` (`SendfileSource` in
  `dreamvm-resources`) so `file:sendfile/2,5` and `socket:sendfile/5` transfer
  both host descriptors and embedded archive entries without a dependency cycle.
- **`net` (`src/net/core_inet.rs`, `#![forbid(unsafe_code)]`)**: owns two-state
  `ColdRef` socket handles, non-blocking poll/select readiness, controlling
  process migration (`{error, not_owner}`), active `once`/`N`/`true`/`false`
  delivery, and `socket:open/2` descriptor adoption.
  - Classic `inet_drv` GETOPTS for `multicast_if` deterministically writes both
    the interface value and family word within the returned buffer rather than
    reproducing OTP's out-of-bounds buffer bug documented in
    [`upstream-issues.md`](../process/upstream-issues.md#otp-inet-ipv6-multicast-if-read).
- **`os-mon` (`src/os_mon/`)**: reads `/proc/loadavg`, `/proc/meminfo`,
  `/proc/stat`, `/proc/mounts`, and `statvfs(2)` via safe `rustix` on Linux,
  returning OTP fallback shapes (`0`, `[]`, `undefined`) on non-Linux hosts.
- **`ports` (`src/port/`)**: implements non-blocking pipe readers/writers,
  `OsReadFraming` (`stream`, `{packet, 1 | 2 | 4}`, `line` / `{line, Max}`),
  `+Q` port ceilings, busy hysteresis watermarks, classic `tcp_inet`/`udp_inet`
  framing (`erly-etf::packet`) with `TCP_REQ_SENDFILE` and `{netns, Path}`,
  and `dbg` trace drivers (`trace_ip_drv`, `trace_file_drv`).

## Safety and FFI

`Cargo.toml` sets `unsafe_code = "deny"` and opens `#![allow(unsafe_code)]`
only in three audited ADR 0021 modules:

- `src/fs/adopt_fd.rs`: turns a caller descriptor integer into an owned `File`
  for `prim_file:file_desc_to_ref_nif/1` via `BorrowedFd::borrow_raw` and
  `OwnedFd::from_raw_fd`.
- `src/net/raw_sockopt.rs`: arbitrary-payload `setsockopt`/`getsockopt`,
  `getsockname`/`getpeername` into zeroed `sockaddr_storage`,
  `recvmsg`/`recvmmsg`/`sendmsg`/`sendmmsg` `cmsghdr` handling, interface
  `ioctl` calls, and `socket:open/2` descriptor adoption.
- `src/net/net_nif.rs`: POSIX `getnameinfo(3)`, `getservbyname(3)`,
  `getservbyport(3)`, `if_nameindex(3)`, and `getifaddrs(3)` behind owned Rust
  return values.

All `core_file.rs`, `core_inet.rs`, `os_mon/`, and `port/` modules enforce
`#![forbid(unsafe_code)]`. When built with `--no-default-features`,
`dreamvm-bif-io` compiles with zero optional I/O dependencies as a minimal
link-anchor stub.

## Verification

- `tests/core_file_otp29.rs`: POSIX parity, VFS policies, filename encoding,
  `ipread`, and embedded virtual files against pinned OTP.
- `tests/core_inet_otp29.rs`: TCP, UDP, Unix-domain sockets, `prim_socket`
  select/abort, options, and name/service lookups against pinned OTP.
- `tests/core_port_e2e.rs`: OS child processes, pipe framing, `exit_status`,
  `nouse_stdio`, backpressure watermarks, `ram_file_drv`, `trace_*_drv`, and
  classic `inet` port parity (`tests/oracles/port_oracle.toml`).
- Unit tests in `os_mon/` (`proc.rs`, `disksup.rs`, `util.rs`) and `port/`
  (`ram_file.rs`, `read_framing.rs`, `trace_file.rs`, `inet/`).
- CLI differential suites (`dream_file_*`, `dream_inet_*`, `dream_socket_*`,
  `dream_net_*`, `dream_classic_driver_diff`, `dream_observer_backend_osmon_diff`).

```bash
mise exec -- cargo nextest run -p dreamvm-bif-io
```
